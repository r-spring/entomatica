// F89: real xterm.js terminal inside an open card of a held running task (Sidebar 0.6.18, CLI 0.19.0).
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3): media/card-terminal.js. Uses vendored xterm.js 6.0.0 & @xterm/addon-fit 0.11.0 (MIT).
(() => {
  const me = document.currentScript, nonce = me?.nonce || '';
  const vendor = (me?.src || '').replace(/card-terminal\.js(?:[?#].*)?$/, 'vendor/xterm/');
  const boundDoc = new Map(), nativeCreate = document.createElement.bind(document);
  const createWithNonce = (n, o) => { const e = nativeCreate(n, o); if (String(n).toLowerCase() === 'style' && nonce) e.nonce = nonce; return e; };
  const termDocument = new Proxy(document, {
    get(t, k) { if (k === 'createElement') return createWithNonce; const v = Reflect.get(t, k, t); return typeof v !== 'function' ? v : boundDoc.get(k) || boundDoc.set(k, v.bind(t)).get(k); },
  });
  const ANSI = ['Black', 'Red', 'Green', 'Yellow', 'Blue', 'Magenta', 'Cyan', 'White'];
  const themeOf = (st) => {
    const get = (...ns) => { for (const n of ns) { const v = st.getPropertyValue(n).trim(); if (v) return v; } };
    const t = {
      background: get('--vscode-terminal-background', '--vscode-panel-background', '--vscode-editor-background'),
      foreground: get('--vscode-terminal-foreground', '--vscode-editor-foreground'),
      cursor: get('--vscode-terminalCursor-foreground', '--vscode-terminal-foreground', '--vscode-editor-foreground'),
      selectionBackground: get('--vscode-terminal-selectionBackground', '--vscode-editor-selectionBackground'),
    };
    for (const c of ANSI) { t[c.toLowerCase()] = get(`--vscode-terminal-ansi${c}`); t[`bright${c}`] = get(`--vscode-terminal-ansiBright${c}`); }
    return Object.fromEntries(Object.entries(t).filter(([, v]) => v !== undefined));
  };

  const hasXterm = () => typeof globalThis.Terminal === 'function' && typeof globalThis.FitAddon?.FitAddon === 'function';
  let loading = null, sweepTimer = null;
  const loadScript = (src) => new Promise((res, rej) => {
    const s = Object.assign(document.createElement('script'), { src, onload: res, onerror: () => rej(new Error(`Could not load ${src}`)) });
    if (nonce) s.nonce = nonce;
    (document.head || document.documentElement).append(s);
  });
  const ensureXterm = () => hasXterm() ? Promise.resolve(true) : !vendor ? Promise.resolve(false) : (loading ||= (async () => {
    try {
      if (!document.querySelector('link[data-card-terminal]')) {
        await new Promise((res, rej) => {
          const link = Object.assign(document.createElement('link'), { rel: 'stylesheet', href: vendor + 'xterm.css' });
          link.dataset.cardTerminal = '1'; link.onload = () => res(); link.onerror = () => { link.remove(); rej(new Error('xterm.css')); };
          (document.head || document.documentElement).append(link);
        });
      }
      if (typeof globalThis.Terminal !== 'function') await loadScript(vendor + 'xterm.js');
      if (typeof globalThis.FitAddon?.FitAddon !== 'function') await loadScript(vendor + 'addon-fit.js');
      return hasXterm();
    } catch { loading = null; return false; }
  })());
  const frame = (fn) => (typeof requestAnimationFrame === 'function' ? requestAnimationFrame(fn) : setTimeout(fn, 16));
  const unframe = (h) => (typeof cancelAnimationFrame === 'function' ? cancelAnimationFrame(h) : clearTimeout(h));
  const BUF_CAP = 256 * 1024, COPY_MAX = 1_000_000, TRUNC_NOTICE = '\r\n[output truncated while hidden]\r\n';
  const managers = new Set();
  const anyCards = () => { for (const m of managers) if (m.size) return true; return false; };
  const stopSweep = () => { if (sweepTimer !== null) { clearInterval(sweepTimer); sweepTimer = null; } };
  const ensureSweep = () => {
    if (sweepTimer === null && anyCards()) sweepTimer = setInterval(() => {
      if (document.hidden) return;
      let live = false;
      for (const m of managers) if (m.size) { m.sweep(); if (m.size) live = true; }
      if (!live) stopSweep();
    }, 2000);
  };
  document.addEventListener('visibilitychange', () => { if (!document.hidden) for (const m of managers) m.flush?.(); });

  window.createCardTerminals = (send, options = {}) => {
    const cards = new Map(), cardsByN = new Map();
    let gens = 0, cachedStamp = null, cachedTheme = null, cachedThemeKey = '', cachedEditorFont = '';
    const readTheme = () => {
      const stamp = `${typeof BoardTheme === 'object' && BoardTheme.rev ? BoardTheme.rev() : 0}|${document.body.className}`;
      if (stamp !== cachedStamp) {
        cachedStamp = stamp;
        const st = getComputedStyle(document.body);
        cachedTheme = themeOf(st);
        cachedThemeKey = JSON.stringify(cachedTheme);
        cachedEditorFont = st.getPropertyValue('--vscode-editor-font-family').trim() || 'monospace';
      }
      return { theme: cachedTheme, themeKey: cachedThemeKey, editorFont: cachedEditorFont };
    };
    const termOptions = (s) => {
      const { theme, themeKey, editorFont } = readTheme();
      return { fontFamily: (s.fontFamily || '').trim() || editorFont,
        fontSize: s.fontSize || 12, scrollback: Number.isInteger(s.scrollback) ? s.scrollback : 2000, cursorBlink: s.cursorBlink === true, theme, themeKey };
    };
    const status = (c, text) => { if (c.status.textContent !== text) c.status.textContent = text; };
    const live = (c) => c.state === 'live';
    const flushBuf = (c) => {
      if (c.raf !== undefined) { unframe(c.raf); c.raf = undefined; }
      if (c.disposed || !c.term || (!c.buf.length && !c.bufDropped)) return;
      const chunk = c.buf.length === 1 ? c.buf[0] : c.buf.join('');
      const dropped = c.bufDropped;
      c.buf.length = 0; c.bufBytes = 0; c.bufDropped = false;
      c.term.write(dropped ? TRUNC_NOTICE + chunk : chunk);
    };
    // xterm parses what it is given later: a new size waits for the output drawn for the old one.
    const resizeTerm = (c, cols, rows) => { flushBuf(c); c.term.write('', () => { if (!c.disposed && c.term && (c.term.cols !== cols || c.term.rows !== rows)) c.term.resize(cols, rows); }); };
    const write = (c, data) => {
      if (!data) return;
      c.buf.push(data); c.bufBytes += data.length;
      while (c.bufBytes > BUF_CAP && c.buf.length > 1) { c.bufBytes -= c.buf.shift().length; c.bufDropped = true; }
      if (c.bufBytes > BUF_CAP && c.buf.length === 1) {
        const s = c.buf[0]; let cut = s.length - BUF_CAP;
        if (cut < s.length) { const cc = s.charCodeAt(cut); if (cc >= 0xdc00 && cc <= 0xdfff) cut += 1; }
        c.buf[0] = s.slice(cut); c.bufBytes = c.buf[0].length; c.bufDropped = true;
      }
      if (!document.hidden && c.raf === undefined) c.raf = frame(() => { c.raf = undefined; flushBuf(c); });
    };
    const attach = (c) => { if (c.pasteTimer !== undefined) { clearTimeout(c.pasteTimer); c.pasteTimer = undefined; } c.pasteFallbackDone = false; c.gen = ++gens; c.state = 'connecting'; c.buf.length = 0; c.bufBytes = 0; c.bufDropped = false; c.term.reset(); c.term.options.disableStdin = true; status(c, 'Connecting…'); send('cardTermOpen', { id: c.n, gen: c.gen }); };
    const mount = (c) => {
      if (c.disposed || c.open || !c.term || !c.node.isConnected || !c.screen.clientWidth) return;
      const create = document.createElement;
      try {
        document.createElement = function (n, o) { const e = create.call(this, n, o); if (String(n).toLowerCase() === 'style' && nonce) e.nonce = nonce; return e; };
        c.term.open(c.screen);
      } catch (err) { status(c, `The terminal could not open: ${err instanceof Error ? err.message : String(err)}`); return; }
      finally { document.createElement = create; }
      c.open = true; attach(c);
    };
    const scheduleMount = (c) => { if (!c.disposed && !c.open && c.mountRaf === undefined) c.mountRaf = frame(() => { c.mountRaf = undefined; mount(c); }); };
    const init = (c, settings) => {
      if (c.disposed || c.term || !hasXterm()) return;
      const { themeKey, ...initial } = termOptions(settings); c.themeKey = themeKey;
      const linkHandler = {
        activate(_e, uri) {
          if (c.disposed || typeof uri !== 'string' || !uri) return;
          let parsed; try { parsed = new URL(uri); } catch { return; }
          if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') { status(c, 'Blocked non-HTTP(S) terminal link.'); return; }
          send('openExternalUrl', { url: parsed.href });
        },
      };
      c.term = new globalThis.Terminal({ documentOverride: termDocument, ...initial, disableStdin: true, allowProposedApi: false, linkHandler });
      c.fit = new globalThis.FitAddon.FitAddon(); c.term.loadAddon(c.fit);
      c.term.onData((data) => { if (!c.disposed && live(c)) send('cardTermInput', { id: c.n, gen: c.gen, data }); });
      const pasteFromClipboard = (c) => {
        if (c.disposed || !live(c) || !c.term) return;
        if (c.pasteTimer !== undefined) { clearTimeout(c.pasteTimer); c.pasteTimer = undefined; }
        c.pasteFallbackDone = false;
        send('cardTerminalPaste', { id: c.n, gen: c.gen });
        if (typeof navigator !== 'undefined' && typeof navigator.clipboard?.readText === 'function') {
          const waitGen = c.gen;
          c.pasteTimer = setTimeout(() => {
            c.pasteTimer = undefined;
            if (c.disposed || c.gen !== waitGen || !live(c) || !c.term) return;
            Promise.resolve(navigator.clipboard.readText()).then((text) => {
              if (!c.disposed && c.gen === waitGen && live(c) && c.term && typeof text === 'string' && text) {
                c.pasteFallbackDone = true;
                c.term.paste(text);
              }
            }).catch(() => {});
          }, 150);
        }
      };
      c.term.attachCustomKeyEventHandler((e) => {
        if (e.type !== 'keydown' || !(e.ctrlKey || e.metaKey) || e.altKey) return true;
        const k = String(e.key).toLowerCase();
        if (k === 'v') {
          if (e.ctrlKey && e.shiftKey && !e.metaKey) {
            e.preventDefault?.();
            e.stopPropagation?.();
            pasteFromClipboard(c);
            return false;
          }
          if (e.metaKey) return false;
        }
        if (k === 'c') {
          if (c.term?.hasSelection()) {
            e.preventDefault?.();
            e.stopPropagation?.();
            if (!c.disposed) {
              const text = c.term.getSelection();
              if (text.length > COPY_MAX) {
                send('copyText', { text: text.slice(0, COPY_MAX) });
                status(c, `Copied first ${COPY_MAX.toLocaleString()} characters (selection exceeded 1 MiB).`);
                c.term.clearSelection();
                return false;
              }
              send('copyText', { text });
            }
            c.term.clearSelection();
            return false;
          }
          if (e.ctrlKey && e.shiftKey && !e.metaKey) {
            e.preventDefault?.();
            e.stopPropagation?.();
            return false;
          }
        }
        return true;
      });
      if (typeof ResizeObserver === 'function') { c.observer = new ResizeObserver(() => scheduleMount(c)); c.observer.observe(c.screen); }
      status(c, 'Connecting…'); scheduleMount(c);
    };
    const dispose = (c, leave = true) => {
      if (c.disposed) return;
      c.disposed = true;
      if (leave && c.open && c.gen && c.state !== 'ended') send('cardTermClose', { id: c.n, gen: c.gen });
      if (c.raf !== undefined) unframe(c.raf);
      if (c.mountRaf !== undefined) unframe(c.mountRaf);
      if (c.pasteTimer !== undefined) { clearTimeout(c.pasteTimer); c.pasteTimer = undefined; }
      c.observer?.disconnect(); try { c.term?.dispose(); } catch {}
      c.term = undefined; cards.delete(c.id);
      if (cardsByN.get(c.n) === c) cardsByN.delete(c.n);
      if (!anyCards()) stopSweep();
    };
    const fallBack = (c, reason) => { if (!c.fellBack) { c.fellBack = true; dispose(c, false); options.onFallback?.(c.id, reason); } };
    const make = (t, settings) => {
      const h = globalThis.EntomaticaCore?.el || el;
      const stateEl = h('span', { cls: 'muted', text: 'Loading the terminal…', attr: { role: 'status' } });
      const fit = h('button', { type: 'button', cls: 'link', text: 'Fit to card', title: 'Give the session this card’s width and height. Every window attached to it is told the new size.', style: { marginLeft: 'auto' },
        on: { click: () => { const d = c.fit?.proposeDimensions?.(); if (d && live(c) && d.cols >= 2 && d.rows >= 2) send('cardTermResize', { id: c.n, gen: c.gen, cols: Math.min(1000, d.cols), rows: Math.min(1000, d.rows) }); } } });
      const again = h('button', { type: 'button', cls: 'link', text: 'Attach again', title: 'Attach to the session once more', hidden: true, on: { click: () => { if (c.open) { again.hidden = true; attach(c); } } } });
      const screen = h('div', { cls: 'card-terminal-screen', attr: { tabindex: '-1' }, style: { height: `${settings.height || 320}px`, overflow: 'auto', minWidth: '0' } });
      const node = h('section', { cls: 'card-terminal', data: { terminalTask: t.id }, attr: { 'aria-label': `Terminal of ${t.title}` }, style: { display: 'flex', flexDirection: 'column', gap: '4px', margin: '6px 0' }, on: { click: (e) => e.stopPropagation() } },
        h('div', { cls: 'card-terminal-header', style: { display: 'flex', alignItems: 'center', gap: '8px' } }, h('span', { text: 'Terminal' }), stateEl, fit, again), screen);
      const c = { id: t.id, n: t.n, attempt: t.attempt || 1, node, screen, status: stateEl, again, open: false, gen: 0, state: 'loading', buf: [], bufBytes: 0, bufDropped: false, cols: 0, rows: 0, away: 0, disposed: false, fellBack: false, height: settings.height, themeKey: '' };
      if (hasXterm()) init(c, settings);
      else ensureXterm().then((ok) => { if (!c.disposed) { if (ok) init(c, settings); else fallBack(c, 'The terminal’s files could not be loaded.'); } });
      return c;
    };
    const MSG = Object.assign(Object.create(null), {
      cardTermSize: (c, m) => { if (!c.term || !(m.cols >= 1 && m.rows >= 1)) return; c.cols = m.cols; c.rows = m.rows; resizeTerm(c, m.cols, m.rows); if (c.state === 'connecting') { c.state = 'live'; c.term.options.disableStdin = false; } status(c, `Live · ${m.cols}×${m.rows}`); },
      cardTermHistory: (c, m) => { if (typeof m.data === 'string') write(c, m.data); },
      cardTermData: (c, m) => { if (typeof m.data === 'string') write(c, m.data); },
      cardTermExit: (c, m) => { c.state = 'ended'; if (c.term) c.term.options.disableStdin = true; status(c, Number.isInteger(m.code) ? `The session ended with exit ${m.code}` : 'The session ended'); },
      cardTermClosed: (c, m) => { if (c.state !== 'ended') { c.state = 'ended'; status(c, m.error ? `Detached: ${m.error}` : 'Detached'); c.again.hidden = false; } if (c.term) c.term.options.disableStdin = true; },
      cardTermFallback: (c, m) => fallBack(c, typeof m.reason === 'string' ? m.reason : ''),
      cardTerminalPasted: (c, m) => {
        if (c.pasteTimer !== undefined) { clearTimeout(c.pasteTimer); c.pasteTimer = undefined; }
        if (c.pasteFallbackDone) { c.pasteFallbackDone = false; return; }
        if (!c.disposed && live(c) && c.term && typeof m.text === 'string' && m.text) c.term.paste(m.text);
      },
    });
    const manager = {
      view(t, settings = {}) {
        let card = cards.get(t.id);
        if (!card) { card = make(t, settings); cards.set(t.id, card); cardsByN.set(t.n, card); }
        else if (card.open && card.term && card.attempt !== (t.attempt || 1) && (t.state === 'running' || t.state === 'starting')) {
          card.attempt = t.attempt || 1; card.n = t.n; cardsByN.set(t.n, card); card.again.hidden = true; attach(card);
        }
        ensureSweep();
        card.away = 0;
        if (settings.height && settings.height !== card.height) { card.height = settings.height; card.screen.style.height = `${settings.height}px`; }
        if (card.term) {
          const next = termOptions(settings);
          for (const k of ['fontFamily', 'fontSize', 'scrollback', 'cursorBlink']) if (card.term.options[k] !== next[k]) card.term.options[k] = next[k];
          if (card.themeKey !== next.themeKey) { card.themeKey = next.themeKey; card.term.options.theme = next.theme; }
        }
        scheduleMount(card); return card.node;
      },
      message(m) {
        const c = cardsByN.get(m.id) || (typeof m.id === 'string' ? cardsByN.get(Number(m.id)) : undefined);
        if (!c || !Object.hasOwn(MSG, m.type)) return;
        if (m.type === 'cardTerminalPasted' ? (m.gen === undefined || m.gen === c.gen) : m.gen === c.gen) MSG[m.type](c, m);
      },
      flush() { for (const c of cards.values()) flushBuf(c); },
      focus(id) { const c = cards.get(id); if (c?.term && c.open) c.term.focus(); },
      sweep() { if (document.hidden) return; for (const c of [...cards.values()]) { if (c.node.isConnected) c.away = 0; else if (++c.away >= 2) dispose(c); } },
      dispose() { for (const c of [...cards.values()]) dispose(c); managers.delete(manager); if (!anyCards()) stopSweep(); },
      get size() { return cards.size; },
    };
    managers.add(manager);
    return manager;
  };
  window.addEventListener('message', (e) => { if (typeof e.data?.type === 'string' && e.data.type.startsWith('cardTerm')) for (const mgr of managers) mgr.message(e.data); });
})();
