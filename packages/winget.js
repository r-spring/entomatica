#!/usr/bin/env node
'use strict';
// Writes the three winget manifests of a released version:
//   node packages/winget.js VERSION SHA256-OF-THE-WINDOWS-ZIP YYYY-MM-DD OUT
// OUT is a clone of microsoft/winget-pkgs, or any folder. Check them with `winget validate`.
const fs = require('fs');
const path = require('path');

const [version, sha, date, out] = process.argv.slice(2);
if (!/^\d+\.\d+\.\d+$/.test(version || '') || !/^[0-9a-f]{64}$/i.test(sha || '') || !/^\d{4}-\d\d-\d\d$/.test(date || '') || !out) {
  throw new Error('Use: node packages/winget.js VERSION SHA256 YYYY-MM-DD OUT');
}
const [yr, mo, dy] = date.split('-').map((n) => Number.parseInt(n, 10));
const parsedDate = new Date(Date.UTC(yr, mo - 1, dy));
if (parsedDate.getUTCFullYear() !== yr || parsedDate.getUTCMonth() !== mo - 1 || parsedDate.getUTCDate() !== dy) {
  throw new Error(`Invalid calendar date: ${date}`);
}
const outRoot = path.resolve(out);
const id = 'r-spring.Entomatica';
const schema = '1.28.0';
const repo = 'https://github.com/r-spring/entomatica';
const folder = path.join(outRoot, 'manifests', 'r', ...id.split('.'), version);
fs.mkdirSync(folder, { recursive: true });
const write = (name, type, lines) =>
  fs.writeFileSync(
    path.join(folder, name),
    [`# yaml-language-server: $schema=https://aka.ms/winget-manifest.${type}.${schema}.schema.json`, '', `PackageIdentifier: ${id}`, `PackageVersion: ${version}`, ...lines, `ManifestType: ${type}`, `ManifestVersion: ${schema}`, ''].join('\n'),
  );

write(`${id}.yaml`, 'version', ['DefaultLocale: en-US']);
write(`${id}.installer.yaml`, 'installer', [
  'InstallerType: zip',
  'NestedInstallerType: portable',
  'NestedInstallerFiles:',
  ...['entomatica', 'entomatica-claude', 'entomatica-codex', 'entomatica-grok'].flatMap((name) => [`- RelativeFilePath: ${name}.exe`, `  PortableCommandAlias: ${name}`]),
  // The four find each other by their folder, so that is what goes on the PATH.
  'ArchiveBinariesDependOnPath: true',
  `ReleaseDate: ${date}`,
  'Installers:',
  '- Architecture: x64',
  `  InstallerUrl: ${repo}/releases/download/v${version}/entomatica-windows-x64.zip`,
  `  InstallerSha256: ${sha.toUpperCase()}`,
]);
write(`${id}.locale.en-US.yaml`, 'defaultLocale', [
  'PackageLocale: en-US',
  'Publisher: r-spring',
  'PublisherUrl: https://github.com/r-spring',
  `PublisherSupportUrl: ${repo}/issues`,
  'PackageName: Entomatica',
  'PackageUrl: https://entomati.ca',
  'License: GPL-3.0-only',
  `LicenseUrl: ${repo}/blob/main/LICENSE`,
  'ShortDescription: All your AI accounts in one workspace. Claude, Codex, Grok and Antigravity tasks on one board, from any terminal.',
  'Moniker: entomatica',
  'Tags:',
  ...['ai', 'claude', 'codex', 'coding-agent', 'grok', 'kanban', 'terminal'].map((tag) => `- ${tag}`),
  `ReleaseNotesUrl: ${repo}/releases/tag/v${version}`,
  'Documentations:',
  '- DocumentLabel: Wiki',
  '  DocumentUrl: https://entomati.ca/wiki/',
]);
console.log(folder);
