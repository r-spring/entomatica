'use strict';
// The theme editor's tab (media/theme-editor/): its page, the board's files it draws the sample board from, and the
// theme half made, which is kept for the next time it is opened. It starts nothing and reads no task. GPLv3.
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const { reason } = require('./host-util');
const BOARD = require('./media/board/manifest.js');
const { files } = require('./media/theme-editor/canvas.js');

const DRAFT = 'themeDraft', DRAFT_LIMIT = 128 * 1024, SCRIPTS = ['board/design.js', 'theme-editor/canvas.js', 'theme-editor/model.js', 'theme-editor/editor.js'];

// The board in the frame takes this page's policy, and its nonce with it (editor.js).
function pageHtml({ file, csp, nonce }) {
  return `<!DOCTYPE html>\n<html lang="en">\n<head>\n<meta charset="utf-8">\n<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src ${csp} 'nonce-${nonce}'; script-src 'nonce-${nonce}';">\n<meta name="viewport" content="width=device-width, initial-scale=1">\n<link rel="stylesheet" href="${file('theme-editor/editor.css')}">\n<title>Entomatica Theme Editor</title>\n</head>\n<body>\n${SCRIPTS.map((n) => `<script nonce="${nonce}" src="${file(n)}"></script>`).join('\n')}\n</body>\n</html>`;
}
async function readSources(media) {
  const read = async (name) => [name, await fs.promises.readFile(path.join(media, ...name.split('/')), 'utf8')], { styles, scripts } = files(BOARD);
  const [s, j, [, parts]] = await Promise.all([Promise.all(styles.map(read)), Promise.all(scripts.map(read)), read('board/parts.json')]);
  return { styles: s, scripts: j, parts };
}

// `client` is the sidebar's (extension.js): it keeps the look, and asks for the files a theme is saved to or read from.
function createThemeEditor({ vscode, client }) {
  const memo = client.context.globalState, media = client.media();
  let panel;
  const post = (m) => panel && panel.webview.postMessage(m);
  async function start() {
    const [sources, look] = await Promise.all([readSources(media.fsPath), client.readLook()]), draft = memo.get(DRAFT);
    post({ type: 'start', sources, look, draft: draft && typeof draft === 'object' ? draft : null });
  }
  async function take(m) {
    switch (m && m.type) {
      case 'ready': return start();
      case 'look':
        await client.saveLook(m.look);
        // What was refused is not on the board: the editor hears what is.
        return post({ type: 'look', look: client.look || {} });
      case 'themeDraft': return memo.update(DRAFT, m.draft && typeof m.draft === 'object' && Buffer.byteLength(JSON.stringify(m.draft)) <= DRAFT_LIMIT ? m.draft : undefined);
      case 'exportTheme': return client.exportTheme(m.name, m.text);
      case 'importTheme': return client.importTheme(panel.webview);
      default: return undefined;
    }
  }
  function open() {
    if (panel) return panel.reveal();
    const mine = panel = vscode.window.createWebviewPanel('entomatica.themeEditor', 'Entomatica Theme Editor', vscode.ViewColumn.Active, { enableScripts: true, retainContextWhenHidden: true, localResourceRoots: [media] });
    const { webview } = mine;
    const msgSub = webview.onDidReceiveMessage((m) => Promise.resolve(take(m)).catch((e) => client.err(reason(e))));
    mine.onDidDispose(() => { msgSub?.dispose?.(); if (panel === mine) panel = undefined; });
    webview.html = pageHtml({ file: (n) => webview.asWebviewUri(vscode.Uri.joinPath(media, ...n.split('/'))), csp: webview.cspSource, nonce: crypto.randomBytes(16).toString('base64') });
    return undefined;
  }
  return { open, look: (look) => post({ type: 'look', look }), dispose() { const p = panel; panel = undefined; if (p) try { p.dispose(); } catch { /* closed */ } } };
}

module.exports = { createThemeEditor, pageHtml, readSources };
