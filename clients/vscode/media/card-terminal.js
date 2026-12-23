// F89: a real terminal inside the open card of a held running task (Sidebar 0.6.18, engine 0.19.0).
// The page's half: one xterm.js terminal per open card, kept across redraws, fed by the editor from
// `entomatica attach ID --frames` (card-terminal.js beside extension.js). Keys go back as they are
// typed. The terminal is drawn at the session's own size, which the command sends; Fit to card
// asks the session to take the card's size instead, and every attached client is told.
//
// Adapted from the original app's card terminal (media/card-terminal.js,
// r-spring/entomatical development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL
// version 3 by its LICENSE file): the nonce on xterm's style elements, the theme read from VS
// Code's terminal colors, lazy loading of the vendored xterm files, writes batched to one per
// animation frame, and copying a selection with Ctrl+C. Changed: no generations or replays from a
// pty the editor owns; the command's frames (size, history, output, exit) drive it; the session's
// size is followed rather than imposed; the styles are set from script, since the page allows no
// inline style; a card whose session cannot give frames falls back to the screen and type box.
//
// Uses xterm.js 6.0.0 and @xterm/addon-fit 0.11.0, vendored unchanged in media/vendor/xterm/ from
// npm (MIT License, Copyright (c) 2017-2019 The xterm.js authors, (c) 2014-2016 SourceLair Private
// Company, (c) 2012-2013 Christopher Jeffrey; the full text is in media/vendor/xterm/LICENSE and
// LICENSE-addon-fit).
(() => {
  const me = document.currentScript;
  const nonce = (me && me.nonce) || "";
  const vendor = ((me && me.src) || "").replace(/card-terminal\.js(?:[?#].*)?$/, "vendor/xterm/");
  const boundDoc = new Map(), nativeCreate = document.createElement.bind(document);
  const createWithNonce = (name, options) => {
    const element = nativeCreate(name, options);
    if (String(name).toLowerCase() === "style" && nonce) element.nonce = nonce;
    return element;
  };
  // xterm makes its own style elements. The page allows only those with its nonce.
  const termDocument = new Proxy(document, {
    get(target, key) {
      if (key === "createElement") return createWithNonce;
      const value = Reflect.get(target, key, target);
      if (typeof value !== "function") return value;
      return boundDoc.get(key) || boundDoc.set(key, value.bind(target)).get(key);
    },
  });
  const ANSI = ["Black", "Red", "Green", "Yellow", "Blue", "Magenta", "Cyan", "White"];
  const themeOf = (style) => {
    const get = (...names) => { for (const n of names) { const v = style.getPropertyValue(n).trim(); if (v) return v; } return undefined; };
    const theme = {
      background: get("--vscode-terminal-background", "--vscode-panel-background", "--vscode-editor-background"),
      foreground: get("--vscode-terminal-foreground", "--vscode-editor-foreground"),
      cursor: get("--vscode-terminalCursor-foreground", "--vscode-terminal-foreground", "--vscode-editor-foreground"),
      selectionBackground: get("--vscode-terminal-selectionBackground", "--vscode-editor-selectionBackground"),
    };
    for (const c of ANSI) { theme[c.toLowerCase()] = get(`--vscode-terminal-ansi${c}`); theme[`bright${c}`] = get(`--vscode-terminal-ansiBright${c}`); }
    for (const k of Object.keys(theme)) if (theme[k] === undefined) delete theme[k];
    return theme;
  };

  const hasXterm = () => typeof globalThis.Terminal === "function" && typeof globalThis.FitAddon?.FitAddon === "function";
  let loading = null;
  const loadScript = (src) => new Promise((resolve, reject) => {
    const s = document.createElement("script");
    if (nonce) s.nonce = nonce;
    s.src = src; s.onload = () => resolve(); s.onerror = () => reject(new Error(`Could not load ${src}`));
    (document.head || document.documentElement).append(s);
  });
  const ensureXterm = () => {
    if (hasXterm()) return Promise.resolve(true);
    if (!vendor) return Promise.resolve(false);
    return loading || (loading = (async () => {
      try {
        const css = vendor + "xterm.css";
        if (!document.querySelector(`link[data-card-terminal]`)) {
          await new Promise((resolve, reject) => {
            const link = Object.assign(document.createElement("link"), { rel: "stylesheet", href: css });
            link.dataset.cardTerminal = "1";
            link.onload = () => resolve();
            link.onerror = () => { link.remove(); reject(new Error(`Could not load ${css}`)); };
            (document.head || document.documentElement).append(link);
          });
        }
        if (typeof globalThis.Terminal !== "function") await loadScript(vendor + "xterm.js");
        if (typeof globalThis.FitAddon?.FitAddon !== "function") await loadScript(vendor + "addon-fit.js");
        return hasXterm();
      } catch { loading = null; return false; }
    })());
  };
  const frame = (fn) => (typeof requestAnimationFrame === "function" ? requestAnimationFrame(fn) : setTimeout(fn, 16));
  const unframe = (h) => (typeof cancelAnimationFrame === "function" ? cancelAnimationFrame(h) : clearTimeout(h));
  const css = (node, styles) => { for (const [k, v] of Object.entries(styles)) node.style.setProperty(k, v); return node; };
  const managers = new Set();
  let sweepTimer = null;
  const stopSweep = () => { if (sweepTimer !== null) { clearInterval(sweepTimer); sweepTimer = null; } };
  const ensureSweep = () => {
    if (sweepTimer !== null) return;
    sweepTimer = setInterval(() => {
      for (const manager of managers) if (manager.size) manager.sweep();
      if (!managers.size) stopSweep();
    }, 2000);
  };

  // send(type, extra) posts to the editor; options.onFallback(id, reason) is called once when a
  // card's session cannot be drawn here, and the card goes back to its screen and type box.
  window.createCardTerminals = (send, options = {}) => {
    const cards = new Map();
    let gens = 0;
    const termOptions = (settings) => {
      const style = getComputedStyle(document.body);
      const fontFamily = (settings.fontFamily || "").trim() || style.getPropertyValue("--vscode-editor-font-family").trim() || "monospace";
      return { fontFamily, fontSize: settings.fontSize || 12, scrollback: Number.isInteger(settings.scrollback) ? settings.scrollback : 2000, cursorBlink: settings.cursorBlink === true, theme: themeOf(style) };
    };
    const status = (card, text) => { if (card.status.textContent !== text) card.status.textContent = text; };
    const live = (card) => card.state === "live";
    const write = (card, data) => {
      card.buf.push(data);
      if (card.raf === undefined) card.raf = frame(() => {
        card.raf = undefined;
        if (card.disposed || !card.term || !card.buf.length) return;
        const chunk = card.buf.length === 1 ? card.buf[0] : card.buf.join("");
        card.buf.length = 0; card.term.write(chunk);
      });
    };
    const attach = (card) => {
      card.gen = ++gens; card.state = "connecting"; card.buf.length = 0;
      card.term.reset(); card.term.options.disableStdin = true;
      status(card, "Connecting…");
      send("cardTermOpen", { id: card.n, gen: card.gen });
    };
    const mount = (card) => {
      if (card.disposed || card.open || !card.term || !card.node.isConnected || !card.screen.clientWidth) return;
      // Required: xterm.js 6.0.0 still calls global document.createElement("style") directly
      // (outside documentOverride) in its style helper; patch temporarily so CSP accepts it.
      const create = document.createElement;
      try {
        document.createElement = function (name, opts) { const el = create.call(this, name, opts); if (String(name).toLowerCase() === "style" && nonce) el.nonce = nonce; return el; };
        card.term.open(card.screen);
      } catch (error) { status(card, `The terminal could not open: ${error instanceof Error ? error.message : String(error)}`); return; }
      finally { document.createElement = create; }
      card.open = true;
      attach(card);
    };
    const scheduleMount = (card) => { if (!card.disposed && !card.open && card.mountRaf === undefined) card.mountRaf = frame(() => { card.mountRaf = undefined; mount(card); }); };
    const init = (card, settings) => {
      if (card.disposed || card.term || !hasXterm()) return;
      const initial = termOptions(settings);
      card.themeKey = JSON.stringify(initial.theme);
      card.term = new globalThis.Terminal({ documentOverride: termDocument, ...initial, disableStdin: true, allowProposedApi: false });
      card.fit = new globalThis.FitAddon.FitAddon(); card.term.loadAddon(card.fit);
      card.term.onData((data) => { if (!card.disposed && live(card)) send("cardTermInput", { id: card.n, gen: card.gen, data }); });
      const copy = () => { if (!card.disposed && card.term?.hasSelection()) send("copyText", { text: card.term.getSelection() }); };
      card.term.attachCustomKeyEventHandler((e) => {
        if (e.type !== "keydown" || !(e.ctrlKey || e.metaKey) || e.altKey) return true;
        const key = String(e.key).toLowerCase();
        // Ctrl+V is the page's paste, which xterm then types. Ctrl+C copies a selection, and is
        // Ctrl+C in the session without one.
        if (key === "v") return false;
        if (key === "c" && card.term?.hasSelection()) { copy(); card.term.clearSelection(); return false; }
        return true;
      });
      if (typeof ResizeObserver === "function") { card.observer = new ResizeObserver(() => scheduleMount(card)); card.observer.observe(card.screen); }
      status(card, "Connecting…");
      scheduleMount(card);
    };
    const make = (t, settings) => {
      const node = css(Object.assign(document.createElement("section"), { className: "card-terminal" }), { display: "flex", "flex-direction": "column", gap: "4px", margin: "6px 0" });
      node.dataset.terminalTask = t.id;
      node.setAttribute("aria-label", `Terminal of ${t.title}`);
      const head = css(Object.assign(document.createElement("div"), { className: "card-terminal-header" }), { display: "flex", "align-items": "center", gap: "8px" });
      const label = Object.assign(document.createElement("span"), { textContent: "Terminal" });
      const state = Object.assign(document.createElement("span"), { className: "muted", textContent: "Loading the terminal…" });
      state.setAttribute("role", "status");
      const fit = Object.assign(document.createElement("button"), { type: "button", className: "link", textContent: "Fit to card", title: "Give the session this card’s width and height. Every window attached to it is told the new size." });
      css(fit, { "margin-left": "auto" });
      const again = Object.assign(document.createElement("button"), { type: "button", className: "link", textContent: "Attach again", title: "Attach to the session once more" });
      again.hidden = true;
      head.append(label, state, fit, again);
      const screen = css(Object.assign(document.createElement("div"), { className: "card-terminal-screen" }), { height: `${settings.height || 320}px`, overflow: "auto", "min-width": "0" });
      screen.setAttribute("tabindex", "-1");
      node.append(head, screen);
      const card = { id: t.id, n: t.n, node, screen, status: state, again, term: undefined, fit: undefined, open: false, gen: 0, state: "loading", buf: [], raf: undefined, mountRaf: undefined, observer: undefined, cols: 0, rows: 0, away: 0, disposed: false, fellBack: false, height: settings.height, themeKey: "" };
      node.addEventListener("click", (e) => e.stopPropagation());
      fit.addEventListener("click", () => {
        const dims = card.fit?.proposeDimensions?.();
        if (dims && live(card) && dims.cols >= 2 && dims.rows >= 2) send("cardTermResize", { id: card.n, gen: card.gen, cols: Math.min(1000, dims.cols), rows: Math.min(1000, dims.rows) });
      });
      again.addEventListener("click", () => { if (card.open) { again.hidden = true; attach(card); } });
      if (hasXterm()) init(card, settings);
      else ensureXterm().then((ok) => { if (card.disposed) return; if (ok) init(card, settings); else fallBack(card, "The terminal’s files could not be loaded."); });
      return card;
    };
    const fallBack = (card, reason) => {
      if (card.fellBack) return;
      card.fellBack = true;
      dispose(card, false);
      if (typeof options.onFallback === "function") options.onFallback(card.id, reason);
    };
    const dispose = (card, leave = true) => {
      if (card.disposed) return;
      card.disposed = true;
      if (leave && card.open && card.gen && card.state !== "ended") send("cardTermClose", { id: card.n, gen: card.gen });
      if (card.raf !== undefined) unframe(card.raf);
      if (card.mountRaf !== undefined) unframe(card.mountRaf);
      card.observer?.disconnect();
      try { card.term?.dispose(); } catch {}
      card.term = undefined;
      cards.delete(card.id);
    };
    const manager = {
      // The terminal's element for an open card. The same element comes back on every redraw.
      view(t, settings = {}) {
        let card = cards.get(t.id);
        if (!card) { card = make(t, settings); cards.set(t.id, card); }
        card.away = 0;
        if (settings.height && settings.height !== card.height) { card.height = settings.height; card.screen.style.setProperty("height", `${settings.height}px`); }
        if (card.term) {
          const next = termOptions(settings);
          for (const k of ["fontFamily", "fontSize", "scrollback", "cursorBlink"]) if (card.term.options[k] !== next[k]) card.term.options[k] = next[k];
          const nextThemeKey = JSON.stringify(next.theme);
          if (card.themeKey !== nextThemeKey) { card.themeKey = nextThemeKey; card.term.options.theme = next.theme; }
        }
        scheduleMount(card);
        return card.node;
      },
      message(m) {
        const card = [...cards.values()].find((c) => c.n === m.id);
        if (!card || m.gen !== card.gen) return;
        switch (m.type) {
          case "cardTermSize":
            if (!card.term || !(m.cols >= 1 && m.rows >= 1)) return;
            card.cols = m.cols; card.rows = m.rows;
            if (card.term.cols !== m.cols || card.term.rows !== m.rows) card.term.resize(m.cols, m.rows);
            if (card.state === "connecting") { card.state = "live"; card.term.options.disableStdin = false; }
            status(card, `Live · ${m.cols}×${m.rows}`);
            return;
          case "cardTermHistory": if (typeof m.data === "string") write(card, m.data); return;
          case "cardTermData": if (typeof m.data === "string") write(card, m.data); return;
          case "cardTermExit":
            card.state = "ended"; if (card.term) card.term.options.disableStdin = true;
            status(card, Number.isInteger(m.code) ? `The session ended with exit ${m.code}` : "The session ended");
            return;
          case "cardTermClosed":
            if (card.state !== "ended") { card.state = "ended"; status(card, m.error ? `Detached: ${m.error}` : "Detached"); card.again.hidden = false; }
            if (card.term) card.term.options.disableStdin = true;
            return;
          case "cardTermFallback": fallBack(card, typeof m.reason === "string" ? m.reason : ""); return;
          default: return;
        }
      },
      focus(id) { const card = cards.get(id); if (card?.term && card.open) card.term.focus(); },
      // A terminal whose card is no longer drawn is left (the session keeps running).
      sweep() { for (const card of [...cards.values()]) { if (card.node.isConnected) card.away = 0; else if (++card.away >= 2) dispose(card); } },
      dispose() { for (const card of [...cards.values()]) dispose(card); managers.delete(manager); if (!managers.size) stopSweep(); },
      get size() { return cards.size; },
    };
    managers.add(manager);
    ensureSweep();
    return manager;
  };
  window.addEventListener("message", (event) => {
    const m = event.data;
    if (!m || typeof m.type !== "string" || !m.type.startsWith("cardTerm")) return;
    for (const manager of managers) manager.message(m);
  });
})();
