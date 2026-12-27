// The theme editor's picture of the board: the board's own page, its files put into one document for a frame, with
// sample.js before them (made-up tasks, and an editor that does nothing) and bridge.js after them (what the theme
// editor asks of it). The host reads the files (extension.js), and the page puts them together with its own nonce.
(function (root) {
  const files = (page) => ({ styles: [...page.styles], scripts: ['theme-editor/sample.js', ...page.scripts, 'theme-editor/bridge.js'] });
  // Text inside an element of the document must not end that element, nor open a comment in it.
  const script = (text) => text.replace(/<\/(script)/gi, '<\\/$1').replace(/<!--/g, '<\\!--');
  const style = (text) => text.replace(/<\/(style)/gi, '<\\/$1');
  // styles and scripts are [name, text] in the order they load. parts is parts.json as text.
  function build({ styles, scripts, parts, nonce = '', bodyClass = 'vscode-dark' }) {
    const own = nonce ? ` nonce="${nonce}"` : '', cls = String(bodyClass).replace(/[^\w -]/g, '');
    return `<!DOCTYPE html>\n<html lang="en">\n<head>\n<meta charset="utf-8">\n<meta name="viewport" content="width=device-width, initial-scale=1">\n<title>The board</title>\n`
      + styles.map(([name, text]) => `<style${own} data-file="${name}">\n${style(text)}\n</style>`).join('\n')
      + `\n</head>\n<body class="${cls}" data-view="editor">\n<script type="application/json" id="board-parts"${own}>${parts.replace(/</g, '\\u003c')}</script>\n`
      + scripts.map(([name, text]) => `<script${own} data-file="${name}">\n${script(text)}\n</script>`).join('\n') + '\n</body>\n</html>';
  }
  const ThemeCanvasPage = { files, build };
  if (typeof module === 'object' && module.exports) module.exports = ThemeCanvasPage;
  else root.ThemeCanvasPage = ThemeCanvasPage;
})(typeof globalThis !== 'undefined' ? globalThis : this);
