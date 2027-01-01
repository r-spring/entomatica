'use strict';
// Getting an add-on from the list in Settings. GitHub is a stand-in, so nothing here uses the network.
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const https = require('node:https');
const os = require('node:os');
const path = require('node:path');
const { Readable } = require('node:stream');
const test = require('node:test');
const zlib = require('node:zlib');

const addons = require('../addons.js');
const store = require('../addon-store.js');

const ID = 'entomatica.wyarden';
function zipOf(files) {
  const body = [], list = [];
  let at = 0;
  for (const [name, text, { mode = 0o100644, size } = {}] of files) {
    const data = Buffer.from(text), raw = zlib.deflateRawSync(data), label = Buffer.from(name);
    const local = Buffer.alloc(30); local.writeUInt32LE(0x04034b50); local.writeUInt16LE(label.length, 26);
    const entry = Buffer.alloc(46); entry.writeUInt32LE(0x02014b50); entry.writeUInt16LE(8, 10); entry.writeUInt32LE(raw.length, 20);
    entry.writeUInt32LE(size ?? data.length, 24); entry.writeUInt16LE(label.length, 28); entry.writeUInt32LE((mode * 65536) >>> 0, 38); entry.writeUInt32LE(at, 42);
    body.push(local, label, raw); list.push(entry, label); at += 30 + label.length + raw.length;
  }
  const names = Buffer.concat(list), end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50); end.writeUInt16LE(files.length, 10); end.writeUInt32LE(names.length, 12); end.writeUInt32LE(at, 16);
  return Buffer.concat([...body, names, end]);
}
const bundle = (version, id = ID) => zipOf([['manifest.json', JSON.stringify({ id, version })], ['lib/run.js', 'run', { mode: 0o100755 }]]);

function github(t, versions, { digest, status = 200 } = {}) {
  const asked = [], files = new Map();
  const releases = versions.map(([version, zip]) => {
    const name = `entomatica.wyarden-${version}.zip`, url = `https://github.com/r-spring/wyarden/releases/download/v${version}/${name}`;
    files.set(url, zip);
    return { assets: [{ name: 'SHA256SUMS' }, { name, size: zip.length, browser_download_url: url, digest: digest ?? `sha256:${crypto.createHash('sha256').update(zip).digest('hex')}` }] };
  });
  t.mock.method(https, 'get', (url, _options, answer) => {
    asked.push(url);
    const data = url.startsWith('https://api.github.com/repos/r-spring/wyarden/') ? Buffer.from(JSON.stringify(releases)) : files.get(url);
    setImmediate(() => answer(Object.assign(Readable.from(data ? [data] : []), { statusCode: data ? status : 404, headers: {} })));
    return { on() { return this; } };
  });
  return asked;
}

function host(t, { installed = [], answer = true, requires = ['ui.panel'] } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ento-store-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const calls = [], posted = [], asked = [];
  let list = installed;
  const client = {
    root: () => root, on: () => true, gone: false, trusted: true, warn: (m) => posted.push({ warn: m }), post: (m) => posted.push(m),
    confirmModal: async (title, detail) => { asked.push([title, detail.join('\n')]); return answer; },
    cliJson: async ([, verb, arg]) => {
      if (verb !== 'list') calls.push(verb);
      if (verb === 'list') return { data: { addons: list } };
      if (verb === 'install') {
        const { id, version } = JSON.parse(fs.readFileSync(path.join(arg, 'manifest.json'), 'utf8')), before = list.find((a) => a.id === id);
        const same = before && requires.every((c) => before.granted.includes(c));
        list = [{ id, version, name: 'Wyarden', requires, optional: [], granted: same ? before.granted : [], enabled: Boolean(same && before.enabled), unsigned: true, state: 'installed' }];
        return { data: list[0] };
      }
      if (verb === 'enable') list = list.map((a) => ({ ...a, enabled: true, granted: requires }));
      return { data: { id: arg, state: verb } };
    },
  };
  const vscode = { workspace: { isTrusted: true, getConfiguration: () => ({ inspect: () => ({}) }) }, window: {} };
  const run = (message) => addons.manage(client, vscode, () => '/usr/bin/entomatica', message, { postMessage: (m) => posted.push(m) });
  return { run, calls, posted, asked, client, error: () => posted.findLast((m) => m.error)?.error, list: () => posted.findLast((m) => m.list)?.list };
}
const leftovers = () => fs.readdirSync(os.tmpdir()).filter((n) => n.startsWith('entomatica-addon-')).length;

test('the list is shown without the network, and says what cannot run here', async (t) => {
  const asked = github(t, []), h = host(t);
  await h.run({ action: 'list' });
  assert.deepEqual(h.posted.find((m) => m.type === 'addonStore').offers.map((o) => o.name), ['Wyarden', 'Ento-zon', 'Battle Royale']);
  assert.deepEqual(asked, []);
  assert.deepEqual(store.offers('win32-x64').map((o) => o.cannot), [undefined, undefined, 'Runs only on Linux x64.']);
});

test('Install downloads the newest version, asks once, and turns it on', async (t) => {
  const before = leftovers(), h = host(t);
  github(t, [['2.9.0', bundle('2.9.0')], ['2.10.0', bundle('2.10.0')]]);
  await h.run({ action: 'get', id: ID });
  assert.deepEqual(h.calls, ['install', 'enable', 'start']);
  assert.equal(h.asked.length, 1);
  assert.equal(h.asked[0][0], 'Turn on Wyarden 2.10.0?');
  assert.match(h.asked[0][1], /This board only/);
  assert.match(h.asked[0][1], /github\.com\/r-spring\/wyarden.*no publisher’s signature[\s\S]*ui\.panel/);
  assert.equal(h.list()[0].enabled, true);
  assert.equal(h.error(), undefined);
  assert.deepEqual(h.posted.findLast((m) => m.type === 'addonStore').busy, {});
  assert.equal(leftovers(), before);
});

test('saying no leaves it installed and off, and an untrusted board installs nothing', async (t) => {
  github(t, [['1.0.0', bundle('1.0.0')]]);
  const no = host(t, { answer: false });
  await no.run({ action: 'get', id: ID });
  assert.deepEqual(no.calls, ['install']);
  assert.equal(no.list()[0].enabled, false);
  const stranger = host(t);
  stranger.client.trusted = false;
  await stranger.run({ action: 'get', id: ID });
  assert.deepEqual(stranger.calls, []);
});

test('a changed file, another add-on or an unknown name is not installed', async (t) => {
  for (const [versions, options, why] of [
    [[['1.0.0', bundle('1.0.0')]], { digest: `sha256:${'0'.repeat(64)}` }, /not the file expected/],
    [[['1.0.0', bundle('1.0.0')]], { digest: '' }, /no release of it that can be checked/],
    [[['1.0.0', bundle('1.0.0', 'evil.addon')]], {}, /another add-on/],
    [[['1.0.0', bundle('1.0.0')]], { status: 403 }, /only so many requests/],
  ]) {
    const h = host(t);
    github(t, versions, options);
    await h.run({ action: 'get', id: ID });
    assert.deepEqual(h.calls, []);
    assert.match(h.error(), why);
    t.mock.restoreAll();
  }
  const h = host(t);
  await h.run({ action: 'get', id: 'not.listed' });
  assert.match(h.error(), /not in the list/);
});

test('an update keeps what was allowed, asks again only for more, and leaves a linked folder alone', async (t) => {
  const old = { id: ID, version: '1.0.0', granted: ['ui.panel'], enabled: true, state: 'running' };
  github(t, [['1.1.0', bundle('1.1.0')]]);
  const same = host(t, { installed: [old] });
  await same.run({ action: 'check-updates' });
  assert.deepEqual(same.posted.at(-1).updates, { [ID]: '1.1.0' });
  assert.equal(same.posted.at(-1).note, '1 update found.');
  await same.run({ action: 'get', id: ID });
  assert.deepEqual(same.calls, ['install', 'stop', 'start']);
  assert.equal(same.asked.length, 0);
  assert.deepEqual(same.posted.findLast((m) => m.type === 'addonStore').updates, {});

  const more = host(t, { installed: [old], requires: ['ui.panel', 'board.tasks'], answer: false });
  await more.run({ action: 'get', id: ID });
  assert.deepEqual(more.calls, ['install', 'stop']);
  assert.match(more.asked[0][1], /other permissions/);

  const off = host(t, { installed: [{ ...old, enabled: false }] });
  await off.run({ action: 'get', id: ID });
  assert.deepEqual([off.calls, off.asked.length], [['install'], 0]);

  const linked = host(t, { installed: [{ ...old, linked: true }] });
  await linked.run({ action: 'check-updates' });
  assert.deepEqual(linked.posted.at(-1).updates, {});
  await linked.run({ action: 'get', id: ID });
  assert.deepEqual(linked.calls, []);
  assert.match(linked.error(), /linked from a folder/);
});

test('a zip file that would write elsewhere, hold a link or grow is refused', async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ento-zip-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  let n = 0;
  const unpack = (zip) => { const at = path.join(dir, String(n += 1)); fs.writeFileSync(`${at}.zip`, zip); return store.unpack(`${at}.zip`, at); };
  for (const name of ['../out', '/out', 'a/../../out', 'C:/out', 'a\\out']) await assert.rejects(unpack(zipOf([[name, 'x']])), /unsafe name/);
  await assert.rejects(unpack(zipOf([['link', '/etc/passwd', { mode: 0o120777 }]])), /holds a link/);
  await assert.rejects(unpack(zipOf([['manifest.json', 'x'.repeat(5000), { size: 10 }]])));
  await assert.rejects(unpack(zipOf([['manifest.json', '{}', { size: 200 * 1024 * 1024 }]])), /more than 128 MB/);
  await assert.rejects(unpack(Buffer.from('not a zip')), /not complete/);
  await assert.rejects(unpack(zipOf([['readme.txt', 'hi']])), /no manifest\.json/);
  const good = await unpack(zipOf([['top/manifest.json', '{}'], ['top/bin/run', 'x', { mode: 0o100755 }]]));
  assert.equal(path.basename(good), 'top');
  if (process.platform !== 'win32') assert.ok(fs.statSync(path.join(good, 'bin/run')).mode & 0o100);
});
