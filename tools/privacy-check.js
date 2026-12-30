#!/usr/bin/env node
'use strict';
// Zero-dependency privacy guard for Entomatica (Node 18+).
// Modes: --all | --staged | --pre-push | --self-test
// Never prints matched secret values, emails, usernames, or private terms.

const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const ZERO_SHA = /^0+$/;
const MAX_BUFFER = 64 * 1024 * 1024;

const FORBIDDEN_PATH_RES = [
  /^reference\//i,
  /^docs\/postmortems\//i,
  /(?:^|\/)\.entomatica(?:\/|$)/i,
  /(?:^|\/)\.entomatical(?:\/|$)/i,
  /(?:^|\/)\.scratch(?:\/|$)/i,
  /(?:^|\/)private\//i,
  /(?:^|\/)\.env(?:\.[^/]+)?$/i,
  /(?:^|\/)\.claude\/settings\.local\.json$/i,
  /\.(?:pem|key|pfx|p12|jks|keystore|kdbx|bundle|vsix|sqlite|sqlite3|db)(?:-(?:wal|shm|journal))?$/i,
  /(?:^|\/)(?:id_rsa|id_dsa|id_ecdsa|id_ed25519)$/i,
  /(?:^|\/)\.(?:npmrc|netrc|pypirc)$/i,
  /(?:^|\/)credentials\.json$/i,
];

const BINARY_EXTS = new Set([
  '.png', '.jpg', '.jpeg', '.gif', '.webp', '.ico', '.bmp',
  '.woff', '.woff2', '.ttf', '.otf', '.pdf',
  '.exe', '.dll', '.so', '.dylib', '.zip', '.tar', '.gz', '.7z',
  '.vsix', '.wasm', '.sqlite', '.sqlite3', '.db',
  '.mp3', '.wav', '.mp4', '.webm', '.mov',
]);

// Common real gTLDs/ccTLDs so code tokens like foo@bar.rs do not false-positive.
const REAL_TLDS = new Set([
  'com', 'org', 'net', 'edu', 'gov', 'mil', 'int', 'info', 'biz', 'name', 'pro',
  'aero', 'coop', 'museum', 'invalid',
  'io', 'ai', 'app', 'dev', 'co', 'me', 'ca', 'uk', 'us', 'de', 'fr', 'au', 'nz',
  'eu', 'nl', 'se', 'no', 'fi', 'dk', 'ch', 'at', 'be', 'es', 'it', 'pt', 'pl',
  'cz', 'ro', 'hu', 'gr', 'ie', 'il', 'ua', 'jp', 'kr', 'cn', 'tw', 'hk', 'sg',
  'in', 'br', 'mx', 'ar', 'cl', 'za', 'eg', 'ng', 'ke', 'id', 'ph', 'vn', 'th',
  'tr', 'pk', 'ru', 'tv', 'cc', 'gg', 'fm', 'ly', 'to', 'ws', 'vc', 'ac', 'im',
  'is', 'sh', 'so', 'la', 'ag', 'cx', 'gs', 'ms', 'nu', 'tk',
  'xyz', 'tech', 'online', 'site', 'store', 'shop', 'cloud', 'email', 'mail',
  'studio', 'design', 'software', 'systems', 'network', 'digital', 'agency',
  'media', 'news', 'blog', 'live', 'life', 'world', 'earth', 'space', 'zone',
  'plus', 'team', 'work', 'group', 'company', 'solutions', 'services', 'support',
  'guide', 'wiki', 'tools', 'codes', 'build', 'run', 'club', 'vip', 'win', 'top',
  'fun', 'pub', 'one', 'social', 'community', 'foundation', 'institute',
  'academy', 'center', 'health', 'care', 'law', 'legal', 'tax', 'bank',
  'finance', 'money', 'fund', 'page', 'link', 'click', 'chat', 'bot',
]);

const ALLOWED_EXACT_EMAILS = new Set([
  'git@github.com',
  'git@bitbucket.org',
  'git@ssh.dev.azure.com',
  'example@dev.azure.com',
]);

const ALLOWED_EMAIL_DOMAIN_RE = /^(?:[a-z0-9-]+\.)*(?:noreply\.github\.com|example\.(?:com|org|net|invalid))$/i;
const ALLOWED_NOREPLY_RE = /^(?:(?:[0-9]+\+)?[A-Za-z0-9._%+-]+@(?:users\.)?noreply\.github\.com|github-actions\[bot\]@users\.noreply\.github\.com)$/i;

const ALLOWED_USER_NAMES = new Set([
  'sample', 'dev', 'me', 'someone', 'example', 'u', 'runner', 'test', 'user',
]);

// SHA-256 digests of the 13 private terms (lowercased, single spaces) so publishing
// this script in a public repository does not expose the literal terms.
// Add new terms with: node -e "console.log(require('crypto').createHash('sha256').update('term').digest('hex'))"
const PRIVATE_TERM_HASHES = new Set([
  '68ad9aca2f20063550a88147149459a218cc6b0d32a8f7273eddc29ac6db6bc3',
  'c5440d8492ea5781c0f26b6bdb7357b978259ddcd4dc4e71a6a5aff39020a437',
  'cef1646eea56c949ecce34247d2b3cada515befe959953dcc73816d94caa9411',
  'dbed65166dd1ab09e3c0ef0e012068a0104309d4cc2b47fcdbbba69303c2099f',
  'fb95ce2ad2d770dc90d25c0de1422e3c0e08e3a3f4ccd450a0e91a19012afa52',
  'def949f5a58b598fc3ef525c7ccb4194c999282797df75a7b1a25c5fdf64714c',
  '86c0250a5e529712bd31e85352c17514ee6406e77b394b589e3168df1b19dabf',
  'dfeb41f75fa5194a899089e60547c8d8326c7095a4dd1f40fab53e2e7483b5a8',
  '07268e0d362fbcd6b775d349084f0d768002ec3c0e27b0d6ff67c03fface587d',
  '25394ee6620e2ceb1dc33ce0b0829b2a39439813c16d5b6ef11634bb73ff1afc',
  'efce28ef0274a8c3dc480b95c92d3f1d4469506b34f1c59bb884253203b82b6b',
  'eca7b541689c8fa4dc9aefbad6631153568c269d150c5d720894516f0e9ffbcd',
  '510941ba981b81f43c4298857ed72c8d3036a5e8616d38ff8ee66a57f7e2aa51',
]);

// Exact SHA-256 digests of the known synthetic test fixtures in src/handoff.rs,
// tests/providers.rs, and tests/profiles.rs. Full matched tokens must equal a digest.
const ALLOWED_FAKE_SECRET_HASHES = new Set([
  'a233bc34c7f37540228cca13ac75f8e52fb7a8012d01c10e47f2781c9244dfcd',
  '126e3d9f5686dc5b5c940e40544e713a3b3aec124755e188c7a0e4aceca47975',
  '3631b5f17840df1cb0575b3708c982cf0ad5f89a00a1b1af1dcdf21f75b9a1cf',
  '37a114759416940d32b8b5d14fe189ba6d52e3b2a0563e29f99d6188fba8d504',
  '5ed7dff3906d93779bb92119cfb7109e21117872b588a19a98183d352844fd64',
  'd791f585644388c3a36e578d7a71051687ef6c2ff329a42cd6af6a5e72f8256f',
  'f419886e26c74511ac3a28b1f9f8a7dff3ad6196518b8445d5b441c565b917e2',
]);

const EMAIL_RE = /\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b/g;
const WIN_USER_RE = /\b[A-Za-z](?::|%3[Aa])(?:[/\\]{1,4}|%5[Cc]|%2[Ff])Users(?:[/\\]{1,4}|%5[Cc]|%2[Ff])([A-Za-z0-9._-]+)(?=[/\\"'`\s,;:|)<>\]}%]|$)/gi;
const UNIX_HOME_RE = /(?<![A-Za-z0-9._-])(?:\/|%2[Ff])home(?:\/|%2[Ff])([A-Za-z0-9._-]+)(?=[/"'`\s,;:|)<>\]}%]|$)/gi;
const MAC_USER_RE = /(?<![A-Za-z0-9._-])(?:\/|%2[Ff])Users(?:\/|%2[Ff])([A-Za-z0-9._-]+)(?=[/"'`\s,;:|)<>\]}%]|$)/g;
const WSL_USER_RE = /(?<![A-Za-z0-9._-])\/mnt\/[a-z]\/Users\/([A-Za-z0-9._-]+)(?=[/"'`\s,;:|)<>\]}]|$)/gi;
const UNC_USER_RE = /(?:\\{2,4}|(?<![A-Za-z0-9:._-])\/\/)[A-Za-z0-9._-]+(?:\\{1,4}|\/)(?:[A-Za-z]\$(?:\\{1,4}|\/))?Users(?:\\{1,4}|\/)([A-Za-z0-9._-]+)(?=[/\\"'`\s,;:|)<>\]}]|$)/gi;
const BACKSLASH_HOME_RE = /(?<![A-Za-z0-9._-])\\{1,4}home\\{1,4}([A-Za-z0-9._-]+)(?=[/\\"'`\s,;:|)<>\]}]|$)/gi;
const PERSONAL_PATH_RES = [
  WIN_USER_RE,
  UNIX_HOME_RE,
  MAC_USER_RE,
  WSL_USER_RE,
  UNC_USER_RE,
  BACKSLASH_HOME_RE,
];
const SECRET_RES = [
  /(?<![A-Za-z0-9_])github_pat_[A-Za-z0-9_]{20,}(?![A-Za-z0-9_])/g,
  /(?<![A-Za-z0-9_])gh[pousr]_[A-Za-z0-9]{20,}(?![A-Za-z0-9_])/g,
  /(?<![A-Za-z0-9])(?:AKIA|ASIA)[0-9A-Z]{16}(?![A-Za-z0-9])/g,
  /(?<![A-Za-z0-9_-])sk-[A-Za-z0-9_-]{20,}/g,
  /(?<![A-Za-z0-9_-])xai-[A-Za-z0-9_-]{20,}/g,
  /(?<![A-Za-z0-9_-])glpat-[A-Za-z0-9_-]{20,}/g,
  /(?<![A-Za-z0-9_-])xox[baprs]-[0-9A-Za-z-]{10,}/g,
  /(?<![A-Za-z0-9_])hf_[A-Za-z0-9]{20,}(?![A-Za-z0-9_])/g,
  /(?<![A-Za-z0-9_])npm_[A-Za-z0-9]{20,}(?![A-Za-z0-9_])/g,
  /(?<![A-Za-z0-9_-])pypi-[A-Za-z0-9_-]{20,}/g,
  /(?<![A-Za-z0-9_-])AIza[0-9A-Za-z_-]{35}(?![A-Za-z0-9_-])/g,
  /(?<![A-Za-z0-9_.-])ya29\.[0-9A-Za-z_-]{20,}(?![A-Za-z0-9_-])/g,
  /(?<![A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}(?![A-Za-z0-9_-])/g,
];
const PEM_RE = /BEGIN (?:(?:RSA|EC|DSA|OPENSSH|ENCRYPTED|PGP) )?PRIVATE KEY(?: BLOCK)?/;
const PROFILES_TEST_PEM_RE = new RegExp('^\\s*"-----' + 'BEGIN ' + 'PRIVATE KEY-----",?\\s*$');
const WORD_RE = /[A-Za-z0-9]+/g;
const SEP_GAP_RE = /^[ \t_.-]+$/;
const CAMEL_SPLIT_RE = /[A-Z]+(?=[A-Z][a-z]|[0-9]|$)|[A-Z]?[a-z]+|[0-9]+/g;

const hashCache = new Map();
function sha256(value) {
  let digest = hashCache.get(value);
  if (!digest) {
    digest = crypto.createHash('sha256').update(value).digest('hex');
    if (hashCache.size < 200000) hashCache.set(value, digest);
  }
  return digest;
}

function normalizePath(filePath) {
  return filePath.replace(/\\/g, '/').replace(/^\.\//, '');
}

function isForbiddenPath(filePath) {
  const norm = normalizePath(filePath);
  return FORBIDDEN_PATH_RES.some((re) => re.test(norm));
}

function isBinaryPath(filePath) {
  return BINARY_EXTS.has(path.extname(filePath).toLowerCase());
}

function isBinaryBuffer(buf) {
  const limit = Math.min(buf.length, 8192);
  for (let i = 0; i < limit; i++) {
    if (buf[i] === 0) return true;
  }
  return false;
}

function hasDisallowedEmail(line) {
  EMAIL_RE.lastIndex = 0;
  let match;
  while ((match = EMAIL_RE.exec(line)) !== null) {
    const email = match[0].toLowerCase();
    const at = email.lastIndexOf('@');
    const domain = email.slice(at + 1);
    const tld = domain.slice(domain.lastIndexOf('.') + 1);
    if (!REAL_TLDS.has(tld)) continue;
    if (ALLOWED_EXACT_EMAILS.has(email)) continue;
    if (ALLOWED_EMAIL_DOMAIN_RE.test(domain)) continue;
    const before = line.slice(Math.max(0, match.index - 20), match.index).toLowerCase();
    if (email === 'pw' + '@github.com' && before.endsWith('user:')) continue;
    if (email === 'ghp_secret' + '@github.com' && before.endsWith('x-access-token:')) continue;
    return true;
  }
  return false;
}

function hasPersonalUserPath(line) {
  for (const re of PERSONAL_PATH_RES) {
    re.lastIndex = 0;
    let match;
    while ((match = re.exec(line)) !== null) {
      if (!ALLOWED_USER_NAMES.has(match[1].toLowerCase())) return true;
    }
  }
  return false;
}

function hasRealSecret(relPath, line) {
  for (const re of SECRET_RES) {
    re.lastIndex = 0;
    let match;
    while ((match = re.exec(line)) !== null) {
      if (!ALLOWED_FAKE_SECRET_HASHES.has(sha256(match[0]))) return true;
    }
  }
  if (PEM_RE.test(line)) {
    const norm = normalizePath(relPath);
    if (!(norm === 'tests/profiles.rs' && PROFILES_TEST_PEM_RE.test(line))) return true;
  }
  return false;
}

function hasPrivateTerm(line, hashSet = PRIVATE_TERM_HASHES) {
  WORD_RE.lastIndex = 0;
  let prev2 = null;
  let prev1 = null;
  let gap2 = null;
  let prevEnd = -1;
  let match;
  while ((match = WORD_RE.exec(line)) !== null) {
    const raw = match[0];
    const word = raw.toLowerCase();
    if (hashSet.has(sha256(word))) return true;
    const parts = raw.match(CAMEL_SPLIT_RE);
    if (parts && parts.length > 1) {
      for (let i = 0; i < parts.length; i++) {
        const p0 = parts[i].toLowerCase();
        if (hashSet.has(sha256(p0))) return true;
        if (i + 1 < parts.length) {
          const p1 = parts[i + 1].toLowerCase();
          if (hashSet.has(sha256(`${p0} ${p1}`)) || hashSet.has(sha256(`${p0}-${p1}`))) return true;
          if (i + 2 < parts.length) {
            const p2 = parts[i + 2].toLowerCase();
            if (hashSet.has(sha256(`${p0} ${p1} ${p2}`))) return true;
          }
        }
      }
    }
    const gap1 = prev1 !== null ? line.slice(prevEnd, match.index) : null;
    if (prev1 !== null && SEP_GAP_RE.test(gap1)) {
      if (hashSet.has(sha256(`${prev1} ${word}`))) return true;
      if (hashSet.has(sha256(`${prev1}-${word}`))) return true;
      if (hashSet.has(sha256(`${prev1}${word}`))) return true;
      if (prev2 !== null && SEP_GAP_RE.test(gap2)) {
        if (hashSet.has(sha256(`${prev2} ${prev1} ${word}`))) return true;
        if (hashSet.has(sha256(`${prev2}-${prev1}-${word}`))) return true;
      }
    }
    prev2 = prev1;
    gap2 = gap1;
    prev1 = word;
    prevEnd = match.index + raw.length;
  }
  return false;
}

function scanLine(relPath, line, termHashes = PRIVATE_TERM_HASHES) {
  const rules = [];
  if (hasDisallowedEmail(line)) rules.push('email');
  if (hasPersonalUserPath(line)) rules.push('user-path');
  if (hasRealSecret(relPath, line)) rules.push('secret');
  if (hasPrivateTerm(line, termHashes)) rules.push('private-term');
  return rules;
}

function formatFinding(location, rule) {
  return `${location} [${rule}]`;
}

function scanDiff(diffText, prefix = '', termHashes = PRIVATE_TERM_HASHES) {
  const findings = [];
  let currentFile = null;
  let isSymlink = false;
  let lineNo = 0;
  const lines = diffText.split(/\r?\n/);
  for (const raw of lines) {
    if (raw.startsWith('diff --git ')) {
      currentFile = null;
      isSymlink = false;
      lineNo = 0;
      continue;
    }
    if (raw === 'new file mode 120000' || raw === 'new mode 120000' || /^index [0-9a-f]+\.\.[0-9a-f]+ 120000$/i.test(raw)) {
      isSymlink = true;
      continue;
    }
    if (raw.startsWith('+++ ')) {
      const target = raw.slice(4).replace(/\t.*$/, '');
      currentFile = target === '/dev/null' ? null : normalizePath(target.replace(/^b\//, ''));
      lineNo = 0;
      continue;
    }
    if (raw.startsWith('@@ ')) {
      const m = /\+(\d+)(?:,\d+)?/.exec(raw);
      lineNo = m ? Number.parseInt(m[1], 10) : 0;
      continue;
    }
    if (!currentFile || (!isSymlink && isBinaryPath(currentFile))) continue;
    if (raw.startsWith('+') && !raw.startsWith('+++')) {
      const added = raw.slice(1);
      const loc = prefix ? `${prefix} ${currentFile}:${lineNo}` : `${currentFile}:${lineNo}`;
      if (isSymlink && isForbiddenPath(added)) {
        findings.push(formatFinding(loc, 'forbidden-path'));
      }
      for (const rule of scanLine(currentFile, added, termHashes)) {
        findings.push(formatFinding(loc, rule));
      }
      lineNo++;
    } else if (raw.startsWith(' ')) {
      lineNo++;
    }
  }
  return findings;
}

function git(args, opts = {}) {
  return execFileSync('git', ['-c', 'core.quotepath=false', ...args], {
    encoding: opts.encoding ?? 'utf8',
    maxBuffer: MAX_BUFFER,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
}

function scanAll() {
  const findings = [];
  const raw = git(['ls-files', '-z']);
  const files = raw.split('\0').filter(Boolean);
  let missing = 0;
  for (const file of files) {
    const norm = normalizePath(file);
    if (isForbiddenPath(norm)) {
      findings.push(formatFinding(norm, 'forbidden-path'));
    }
    if (isBinaryPath(norm)) continue;
    let stat;
    try {
      stat = fs.lstatSync(file);
    } catch {
      missing++;
      continue;
    }
    if (stat.isSymbolicLink()) {
      const linkTarget = fs.readlinkSync(file);
      if (isForbiddenPath(linkTarget)) {
        findings.push(formatFinding(`${norm} (symlink)`, 'forbidden-path'));
      }
      for (const rule of scanLine(norm, linkTarget)) {
        findings.push(formatFinding(`${norm} (symlink)`, rule));
      }
      continue;
    }
    if (!stat.isFile()) continue;
    const buf = fs.readFileSync(file);
    if (isBinaryBuffer(buf)) continue;
    const lines = buf.toString('utf8').split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      for (const rule of scanLine(norm, lines[i])) {
        findings.push(formatFinding(`${norm}:${i + 1}`, rule));
      }
    }
  }
  if (missing > 0) {
    process.stderr.write(`privacy-check: skipped ${missing} tracked file(s) missing on disk\n`);
  }
  return findings;
}

function scanStaged() {
  const findings = [];
  const namesRaw = git(['diff', '--cached', '--name-only', '-z', '--diff-filter=ACMR']);
  for (const file of namesRaw.split('\0').filter(Boolean)) {
    const norm = normalizePath(file);
    if (isForbiddenPath(norm)) findings.push(formatFinding(norm, 'forbidden-path'));
  }
  const diff = git([
    'diff', '--cached', '-U0', '--no-color', '--no-ext-diff', '--no-renames',
    '--src-prefix=a/', '--dst-prefix=b/', '--diff-filter=ACMR',
  ]);
  findings.push(...scanDiff(diff));
  return findings;
}

function isAllowedCommitEmail(email) {
  return ALLOWED_NOREPLY_RE.test(email.trim());
}

function scanCommitMeta(shortSha, metaRaw, termHashes = PRIVATE_TERM_HASHES) {
  const findings = [];
  const parts = metaRaw.split('\0');
  const authorEmail = parts[0] || '';
  const committerEmail = parts[1] || '';
  const authorName = parts[2] || '';
  const committerName = parts[3] || '';
  const message = parts.slice(4).join('\0');
  if (!isAllowedCommitEmail(authorEmail)) {
    findings.push(formatFinding(shortSha, 'author-email'));
  }
  if (!isAllowedCommitEmail(committerEmail)) {
    findings.push(formatFinding(shortSha, 'committer-email'));
  }
  for (const rule of scanLine('<commit-author>', authorName, termHashes)) {
    findings.push(formatFinding(`${shortSha} author`, rule));
  }
  for (const rule of scanLine('<commit-committer>', committerName, termHashes)) {
    findings.push(formatFinding(`${shortSha} committer`, rule));
  }
  const msgLines = message.split(/\r?\n/);
  for (let i = 0; i < msgLines.length; i++) {
    for (const rule of scanLine('<commit-message>', msgLines[i], termHashes)) {
      findings.push(formatFinding(`${shortSha} message:${i + 1}`, rule));
    }
  }
  return findings;
}

function scanPrePush(remoteName = '') {
  const stdin = fs.readFileSync(0, 'utf8');
  const lines = stdin.split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  if (lines.length === 0) return [];
  const remoteScope = remoteName && /^[A-Za-z0-9._-]+$/.test(remoteName)
    ? `--remotes=${remoteName}`
    : '--remotes';
  const seenCommits = new Set();
  const findings = [];
  for (const line of lines) {
    const parts = line.split(/\s+/);
    if (parts.length < 4) throw new Error('Invalid pre-push stdin line');
    const localSha = parts[1];
    const remoteSha = parts[3];
    if (ZERO_SHA.test(localSha)) continue;
    const revArgs = ZERO_SHA.test(remoteSha)
      ? ['rev-list', localSha, '--not', remoteScope]
      : ['rev-list', `${remoteSha}..${localSha}`];
    const commits = git(revArgs).split(/\r?\n/).filter(Boolean);
    for (const sha of commits) {
      if (seenCommits.has(sha)) continue;
      seenCommits.add(sha);
      const shortSha = sha.slice(0, 12);
      const meta = git(['log', '-1', '--format=%ae%x00%ce%x00%an%x00%cn%x00%B', sha]).replace(/\r?\n$/, '');
      findings.push(...scanCommitMeta(shortSha, meta));
      const pathsRaw = git([
        'diff-tree', '-r', '--root', '--first-parent', '-m',
        '--no-commit-id', '--name-only', '-z', '--diff-filter=ACMR', sha,
      ]);
      for (const file of pathsRaw.split('\0').filter(Boolean)) {
        const norm = normalizePath(file);
        if (isForbiddenPath(norm)) {
          findings.push(formatFinding(`${shortSha} ${norm}`, 'forbidden-path'));
        }
      }
      const diff = git([
        'diff-tree', '-r', '-p', '--root', '--first-parent', '-m',
        '--no-color', '--no-ext-diff', '--no-renames', '--src-prefix=a/', '--dst-prefix=b/',
        '--unified=0', '--diff-filter=ACMR', sha,
      ]);
      findings.push(...scanDiff(diff, shortSha));
    }
  }
  return findings;
}

function runSelfTest() {
  // Rule 1: forbidden paths
  for (const bad of [
    'reference/foo.md',
    'docs/postmortems/report.md',
    '.entomatica/board.sqlite3',
    '.entomatical/state.json',
    '.scratch/tmp.txt',
    'src/.env',
    '.env.local',
    'keys/server.pem',
    'id.key',
    'cert.pfx',
    'cert.p12',
    'store.jks',
    'vault.keystore',
    'secrets.kdbx',
    'repo.bundle',
    'entomatica.vsix',
    'data.sqlite',
    'data.sqlite3',
    'data.sqlite-wal',
    'data.sqlite-shm',
    'data.sqlite3-wal',
    'data.sqlite3-shm',
    'state.db',
    'ssh/id_rsa',
    'ssh/id_ed25519',
    '.npmrc',
    '.netrc',
    'credentials.json',
    'private/notes.md',
    '.claude/settings.local.json',
  ]) {
    assert.equal(isForbiddenPath(bad), true, `expected forbidden path: ${bad}`);
  }
  for (const good of ['src/main.rs', 'clients/vscode/extension.js', 'docs/guide.md', 'README.md']) {
    assert.equal(isForbiddenPath(good), false, `unexpected forbidden path: ${good}`);
  }

  // Rule 2: emails (built dynamically so this file stays clean)
  assert.equal(hasDisallowedEmail('alice' + '@' + 'example.com'), false);
  assert.equal(hasDisallowedEmail('fixture' + '@' + 'example.invalid'), false);
  assert.equal(hasDisallowedEmail('12345+octocat' + '@' + 'users.noreply.github.com'), false);
  assert.equal(hasDisallowedEmail('git' + '@' + 'github.com'), false);
  assert.equal(hasDisallowedEmail('git' + '@' + 'gitlab.example.com'), false);
  assert.equal(hasDisallowedEmail('git' + '@' + 'bitbucket.org'), false);
  assert.equal(hasDisallowedEmail('git' + '@' + 'ssh.dev.azure.com'), false);
  assert.equal(hasDisallowedEmail('example' + '@' + 'dev.azure.com'), false);
  assert.equal(hasDisallowedEmail('https://user:' + 'pw' + '@' + 'github.com/org/repo'), false);
  assert.equal(hasDisallowedEmail('https://x-access-token:' + 'ghp_secret' + '@' + 'github.com/org/repo'), false);
  assert.equal(hasDisallowedEmail('@vscode/vsce @types/node actions/checkout@v6 foo@bar.rs'), false);
  assert.equal(hasDisallowedEmail('contact ' + 'alice' + '@' + 'acme.org'), true);
  assert.equal(hasDisallowedEmail('mailto:' + 'bob' + '@' + 'proton.me'), true);

  // Rule 3: personal user paths
  for (const name of ['sample', 'dev', 'me', 'someone', 'example', 'u', 'runner', 'test', 'user']) {
    assert.equal(hasPersonalUserPath(`C:/Users/${name}/repo`), false);
    assert.equal(hasPersonalUserPath(`/home/${name}/repo`), false);
    assert.equal(hasPersonalUserPath(`/Users/${name}/repo`), false);
    assert.equal(hasPersonalUserPath(`/mnt/c/Users/${name}/repo`), false);
  }
  assert.equal(hasPersonalUserPath('https://example.com/home/about'), false);
  assert.equal(hasPersonalUserPath('https://example.com/Users/about'), false);
  assert.equal(hasPersonalUserPath('C:\\Users\\' + 'alice\\secret'), true);
  assert.equal(hasPersonalUserPath('C:\\\\\\\\Users\\\\\\\\' + 'alice\\\\\\\\secret'), true);
  assert.equal(hasPersonalUserPath('file:///c%3A/Users/' + 'alice/secret'), true);
  assert.equal(hasPersonalUserPath('/home/' + 'alice/secret'), true);
  assert.equal(hasPersonalUserPath('/Users/' + 'alice/secret'), true);
  assert.equal(hasPersonalUserPath('/mnt/c/Users/' + 'alice/secret'), true);
  assert.equal(hasPersonalUserPath('\\\\fileserver\\Users\\' + 'alice\\docs'), true);
  assert.equal(hasPersonalUserPath('\\\\fileserver\\c$\\Users\\' + 'alice\\docs'), true);
  assert.equal(hasPersonalUserPath('\\home\\' + 'alice\\docs'), true);

  // Rule 4: secrets + exact synthetic fixtures
  assert.equal(hasRealSecret('src/app.rs', 'github_pat_' + 'Z'.repeat(24)), true);
  assert.equal(hasRealSecret('src/app.rs', 'ghp_' + 'Z'.repeat(24)), true);
  assert.equal(hasRealSecret('src/app.rs', 'AKIA' + '0123456789ABCDEF'), true);
  assert.equal(hasRealSecret('src/app.rs', 'ASIA' + '0123456789ABCDEF'), true);
  assert.equal(hasRealSecret('src/app.rs', 'sk-' + 'Q'.repeat(24)), true);
  assert.equal(hasRealSecret('src/app.rs', 'xai-' + 'Q'.repeat(24)), true);
  assert.equal(hasRealSecret('src/app.rs', 'glpat-' + 'Q'.repeat(24)), true);
  assert.equal(hasRealSecret('src/app.rs', 'xoxb-' + '1234567890-abcdef'), true);
  assert.equal(hasRealSecret('src/app.rs', 'hf_' + 'A'.repeat(24)), true);
  assert.equal(hasRealSecret('src/app.rs', 'npm_' + 'A'.repeat(24)), true);
  assert.equal(hasRealSecret('src/app.rs', 'pypi-' + 'A'.repeat(24)), true);
  assert.equal(hasRealSecret('src/app.rs', 'AIza' + 'B'.repeat(35)), true);
  assert.equal(hasRealSecret('src/app.rs', 'ya29.' + 'A'.repeat(24)), true);
  assert.equal(hasRealSecret('src/app.rs', 'eyJ' + 'A'.repeat(12) + '.eyJ' + 'B'.repeat(12) + '.' + 'C'.repeat(12)), true);
  assert.equal(hasRealSecret('src/app.rs', '-----BEGIN ' + 'RSA PRIVATE KEY-----'), true);
  assert.equal(hasRealSecret('src/app.rs', '-----BEGIN ' + 'DSA PRIVATE KEY-----'), true);
  assert.equal(hasRealSecret('src/app.rs', '-----BEGIN ' + 'ENCRYPTED PRIVATE KEY-----'), true);
  assert.equal(hasRealSecret('src/app.rs', '-----BEGIN ' + 'PGP PRIVATE KEY BLOCK-----'), true);
  assert.equal(hasRealSecret('src/app.rs', '-----BEGIN ' + 'PRIVATE KEY-----'), true);
  assert.equal(hasRealSecret('tests/profiles.rs', '  "-----BEGIN ' + 'PRIVATE KEY-----",'), false);
  assert.equal(hasRealSecret('tests/profiles.rs', '-----BEGIN ' + 'PRIVATE KEY-----'), true);
  assert.equal(hasRealSecret('src/handoff.rs', 'sk-' + 'test1234567890abcdef'), false);
  assert.equal(hasRealSecret('src/handoff.rs', 'sk-' + 'test1234567890abcdefEXTRA'), true);
  assert.equal(hasRealSecret('tests/providers.rs', 'ghp_' + 'abcdefghijklmnopqrstuvwxyz0123'), false);
  assert.equal(hasRealSecret('tests/profiles.rs', 'task-scheduler-service-very-long-label'), false);

  // Rule 5: hashed word-boundary matcher (using synthetic digests)
  const testHashes = new Set([
    'c653d37c1e6c5373943ddcea5056f6e4e686d55de9c253e8be552874de082fd1', // privatefixtureterm
    '05eb7810fbd68c20fe8c8101fb02e9e60ecfb58e776ad33d4513f26a30145a83', // private fixturepair
    sha256('private triple phrase'),
  ]);
  assert.equal(hasPrivateTerm('contains PrivateFixtureTerm here', testHashes), true);
  assert.equal(hasPrivateTerm('contains xprivatefixturetermy here', testHashes), false);
  assert.equal(hasPrivateTerm('contains private   FixturePair here', testHashes), true);
  assert.equal(hasPrivateTerm('contains private_fixturepair here', testHashes), true);
  assert.equal(hasPrivateTerm('contains private.fixturepair here', testHashes), true);
  assert.equal(hasPrivateTerm('contains myPrivateFixturepairVar here', testHashes), true);
  assert.equal(hasPrivateTerm('contains private triple phrase here', testHashes), true);
  assert.equal(hasPrivateTerm('newer newerDismissed', PRIVATE_TERM_HASHES), false);
  assert.equal(PRIVATE_TERM_HASHES.size, 13);

  // Rule 6: commit metadata (emails, names, messages)
  assert.equal(isAllowedCommitEmail('12345+user' + '@' + 'users.noreply.github.com'), true);
  assert.equal(isAllowedCommitEmail('github-actions[bot]' + '@' + 'users.noreply.github.com'), true);
  assert.equal(isAllowedCommitEmail('dev' + '@' + 'noreply.github.com'), true);
  assert.equal(isAllowedCommitEmail('alice' + '@' + 'acme.org'), false);
  assert.deepEqual(
    scanCommitMeta(
      'abc123def456',
      [
        '12345+user' + '@' + 'users.noreply.github.com',
        '12345+user' + '@' + 'users.noreply.github.com',
        'PrivateFixtureTerm',
        'Clean Committer',
        'Subject line\n\nBody mentions C:/Users/' + 'alice/repo',
      ].join('\0'),
      testHashes,
    ),
    [
      'abc123def456 author [private-term]',
      'abc123def456 message:3 [user-path]',
    ],
  );

  // Diff line-number parsing (including trailing tab and symlink target checks)
  const diff = [
    'diff --git a/src/demo.rs b/src/demo.rs',
    '+++ b/src/demo.rs\t',
    '@@ -10,0 +42,2 @@',
    '+let clean = 1;',
    '+let bad = "' + 'alice' + '@' + 'acme.org";',
    'diff --git a/link.txt b/link.txt',
    'new file mode 120000',
    '+++ b/link.txt',
    '@@ -0,0 +1 @@',
    '+/Users/' + 'alice/.env',
  ].join('\n');
  assert.deepEqual(scanDiff(diff, 'abc123def456', testHashes), [
    'abc123def456 src/demo.rs:43 [email]',
    'abc123def456 link.txt:1 [forbidden-path]',
    'abc123def456 link.txt:1 [user-path]',
  ]);

  console.log('privacy-check self-test passed');
}

function main() {
  const args = process.argv.slice(2);
  const mode = args[0];
  if (!mode || (mode !== '--pre-push' && args.length !== 1) || (mode === '--pre-push' && args.length > 3)) {
    process.stderr.write('Usage: node tools/privacy-check.js --all|--staged|--pre-push [remote [url]]|--self-test\n');
    process.exit(2);
  }
  try {
    if (mode === '--self-test') {
      runSelfTest();
      return;
    }
    let findings;
    if (mode === '--all') findings = scanAll();
    else if (mode === '--staged') findings = scanStaged();
    else if (mode === '--pre-push') findings = scanPrePush(args[1] || '');
    else {
      process.stderr.write(`Unknown option: ${mode}\n`);
      process.exit(2);
    }
    if (findings.length > 0) {
      for (const line of findings) process.stderr.write(`${line}\n`);
      process.stderr.write(`privacy-check: ${findings.length} finding(s) blocked\n`);
      process.exit(1);
    }
    console.log(`privacy-check (${mode.slice(2)}): clean`);
  } catch (err) {
    process.stderr.write(`privacy-check error: ${err.message}\n`);
    process.exit(2);
  }
}

main();
