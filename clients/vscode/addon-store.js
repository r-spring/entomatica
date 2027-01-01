'use strict';
// The add-ons that Settings → Add-ons offers, and how one is fetched from its GitHub release.
// Nothing here uses the network until the user presses Install, Update or Check for updates.
// Entomatica's own code (GPL-3.0-only; see LICENSE).

const cp = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { promisify } = require('node:util');
const zlib = require('node:zlib');
const { compareVersions, parseJson } = require('./host-util');
const { speechEnv } = require('./speech.js');
const { download, openUrl, resolveTar } = require('./speech-install.js');

const MB = 1024 * 1024;
// The same limits as the command's own install.
const MAX_FILES = 4096, MAX_BYTES = 128 * MB;
const PC = ['win32-x64', 'linux-x64'];

// extras: optional capabilities that are ticked at first, because the add-on shows nothing without them.
const STORE = [
  {
    id: 'entomatica.wyarden', name: 'Wyarden', repo: 'wyarden', file: /^entomatica\.wyarden-(\d+\.\d+\.\d+)\.zip$/,
    about: 'See your agents, their tools and the files they touch live in 3D.',
    needs: 'Needs Node.js 22 or later.', runs: [...PC, 'linux-arm64'], extras: [],
  },
  {
    id: 'ento.zon', name: 'Ento-zon', repo: 'Ento-zon', file: /^ento-zon-addon-v(\d+\.\d+\.\d+)\.zip$/,
    about: 'Compare results and token use for each provider, model and effort.',
    needs: 'Stays empty until you turn on Measurement.', runs: PC, extras: ['ui.slots', 'ui.panel'],
  },
  {
    id: 'spring.battle-royale', name: 'Battle Royale', repo: 'battleroyale', file: /^battle-royale-addon-(\d+\.\d+\.\d+)-linux-x64\.tar\.gz$/,
    about: 'Watch four house bots fight over a puzzle in a throwaway virtual machine. Calls no AI model.',
    needs: 'Needs QEMU, KVM and systemd 257 or later.', runs: ['linux-x64'], extras: ['ui.slots'],
  },
];
const SYSTEMS = { 'win32-x64': 'Windows x64', 'linux-x64': 'Linux x64', 'linux-arm64': 'Linux arm64' };

const storeEntry = (id) => STORE.find((e) => e.id === id);
const offers = (system = `${process.platform}-${process.arch}`) => STORE.map(({ id, name, repo, about, needs, runs, extras }) => ({
  id, name, about, needs, extras, from: `github.com/r-spring/${repo}`,
  ...(runs.includes(system) ? {} : { cannot: `Runs only on ${runs.map((r) => SYSTEMS[r]).join(' and ')}.` }),
}));

// The newest release that has this add-on's file, with the checksum that GitHub lists for it.
async function latest(entry) {
  const { status, body } = await openUrl(`https://api.github.com/repos/r-spring/${entry.repo}/releases?per_page=30`, AbortSignal.timeout(30000));
  const chunks = [];
  let size = 0;
  for await (const chunk of body) { size += chunk.length; if (size > 8 * MB) throw new Error('GitHub’s answer is too long'); chunks.push(chunk); }
  if (status === 403 || status === 429) throw new Error('GitHub allows only so many requests in an hour. Try again later');
  const releases = status === 200 ? parseJson(Buffer.concat(chunks).toString('utf8'), undefined) : undefined;
  if (!Array.isArray(releases)) throw new Error(`GitHub answered ${status}`);
  const found = releases.filter((r) => r && !r.draft && !r.prerelease).flatMap((r) => (Array.isArray(r.assets) ? r.assets : [])).flatMap((a) => {
    const version = entry.file.exec(a?.name || '')?.[1], sha256 = /^sha256:([0-9a-f]{64})$/.exec(a?.digest || '')?.[1];
    const ours = String(a?.browser_download_url).startsWith(`https://github.com/r-spring/${entry.repo}/releases/download/`);
    return version && sha256 && ours && a.size > 0 && a.size <= MAX_BYTES ? [{ version, sha256, size: a.size, url: a.browser_download_url, file: a.name }] : [];
  });
  if (!found.length) throw new Error('GitHub has no release of it that can be checked');
  return found.sort((a, b) => compareVersions(b.version, a.version))[0];
}

function unzip(zip, to) {
  const bad = (why) => new Error(`The zip file cannot be used: ${why}`);
  let end = zip.length - 22;
  while (end >= 0 && zip.readUInt32LE(end) !== 0x06054b50) end -= 1;
  if (end < 0) throw bad('it is not complete');
  const count = zip.readUInt16LE(end + 10);
  if (count > MAX_FILES) throw bad('it holds too many files');
  let at = zip.readUInt32LE(end + 16), total = 0;
  for (let i = 0; i < count; i += 1) {
    if (zip.readUInt32LE(at) !== 0x02014b50) throw bad('its list of files is damaged');
    const flags = zip.readUInt16LE(at + 8), method = zip.readUInt16LE(at + 10), packed = zip.readUInt32LE(at + 20), size = zip.readUInt32LE(at + 24);
    const nameLength = zip.readUInt16LE(at + 28), mode = zip.readUInt32LE(at + 38) >>> 16, local = zip.readUInt32LE(at + 42);
    const name = zip.toString('utf8', at + 46, at + 46 + nameLength);
    at += 46 + nameLength + zip.readUInt16LE(at + 30) + zip.readUInt16LE(at + 32);
    if (!name || /[\\:\x00-\x1f]/.test(name) || name.startsWith('/') || name.split('/').includes('..')) throw bad('a file in it has an unsafe name');
    if ((mode & 0o170000) === 0o120000) throw bad('it holds a link');
    if (name.endsWith('/')) continue;
    if (flags & 1 || ![0, 8].includes(method)) throw bad('it is packed in a way that is not supported');
    total += size;
    if (total > MAX_BYTES) throw bad('it unpacks to more than 128 MB');
    const start = local + 30 + zip.readUInt16LE(local + 26) + zip.readUInt16LE(local + 28), raw = zip.subarray(start, start + packed);
    const data = method ? zlib.inflateRawSync(raw, { maxOutputLength: Math.max(size, 1) }) : raw;
    if (data.length !== size) throw bad('a file in it is damaged');
    const file = path.join(to, name);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, data, { flag: 'wx', mode: mode & 0o111 ? 0o755 : 0o644 });
  }
}

// Unpacks an add-on's file into the new folder `to` and returns the folder that holds its manifest.json.
async function unpack(archive, to) {
  await fs.promises.mkdir(to);
  if (/\.zip$/i.test(archive)) {
    if ((await fs.promises.stat(archive)).size > MAX_BYTES) throw new Error('The zip file is larger than 128 MB');
    unzip(await fs.promises.readFile(archive), to);
  } else await promisify(cp.execFile)(resolveTar(process.platform, process.env), ['-xzf', archive, '-C', to], { windowsHide: true, timeout: 60000, env: speechEnv(null, process.env, process.platform) });
  const inside = (await fs.promises.readdir(to, { withFileTypes: true })).filter((d) => d.isDirectory()).map((d) => path.join(to, d.name));
  const found = [to, ...inside].filter((dir) => fs.existsSync(path.join(dir, 'manifest.json')));
  if (!found.length) throw new Error('There is no add-on in this file: it has no manifest.json');
  return found[0];
}

// Downloads the newest version into the empty folder `work`.
async function fetchAddon(entry, work) {
  const release = await latest(entry), archive = path.join(work, release.file);
  await download(release, archive, { signal: AbortSignal.timeout(600000) });
  const dir = await unpack(archive, path.join(work, 'files'));
  const manifest = parseJson(await fs.promises.readFile(path.join(dir, 'manifest.json'), 'utf8'), {});
  if (manifest?.id !== entry.id || manifest.version !== release.version) throw new Error('The file holds another add-on or another version');
  return { dir, version: release.version };
}

module.exports = { offers, storeEntry, latest, unpack, fetchAddon };
