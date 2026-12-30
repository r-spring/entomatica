'use strict';
// Builds bin/entomatica-rec.exe, Dictate's microphone recorder on Windows, from recorder/recorder.cs with
// the C# compiler that ships with Windows (.NET Framework 4.x). It runs before the sidebar is packaged
// (`vscode:prepublish`). Elsewhere it does nothing: Linux records with pw-record, parecord, arecord, or ffmpeg.
//
// Adapted from Robert's own Entomatical: wrapper/build.ps1, repository
// r-spring/entomatical, branch development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file. Changed: written in Node for npm's script; only the recorder is
// built; no build record is sealed; a failure is said and packaging goes on, and Dictate then says
// that the recorder is missing.
const cp = require('child_process');
const fs = require('fs');
const path = require('path');

const here = path.join(__dirname, '..');
const source = path.join(__dirname, 'recorder.cs');
const out = path.join(here, 'bin', 'entomatica-rec.exe');

if (process.platform !== 'win32') {
  try { fs.rmSync(out, { force: true }); } catch {}
  console.log('Dictate\u2019s Windows recorder is built only on Windows. Linux records with pw-record, parecord, arecord, or ffmpeg.');
  process.exit(0);
}
try { fs.rmSync(out, { force: true }); } catch {}
const windows = process.env.WINDIR || process.env.SystemRoot || 'C:\\Windows';
const csc = ['Framework64', 'Framework'].map((folder) => path.join(windows, 'Microsoft.NET', folder, 'v4.0.30319', 'csc.exe')).find((file) => fs.existsSync(file));
if (!csc) {
  console.error(`Dictate\u2019s recorder was not built: the C# compiler of .NET Framework 4 was not found under ${windows}\\Microsoft.NET.`);
  process.exit(1);
}
fs.mkdirSync(path.dirname(out), { recursive: true });
try {
  cp.execFileSync(csc, ['/nologo', '/optimize', '/target:exe', '/out:' + out, source], { stdio: 'inherit', windowsHide: true });
  console.log('Built ' + out);
} catch (error) {
  try { fs.rmSync(out, { force: true }); } catch {}
  console.error(`Dictate\u2019s recorder failed to compile (${error.message}).`);
  process.exit(1);
}
