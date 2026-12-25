// Entomatica board page: duplicate-task overlap check while typing New task (mirrors src/alike.rs).
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0, GNU GPL version 3):
// tools/board.js (duplicateSignals, findDuplicateCards). Changed: ASCII lowering, cached per-task signals.
const BoardAlike = (() => {
  const COMMON = new Set("about after before board build card cards change check checks create doing done each edit entomatica entomatical extension feature file files finish from have into investigate issue just keep list make more need needs next only open plan prompt really review running session should show some start stop task tasks test tests that their them then there these they this through update using want when where which while with work working workspace write".split(" "));
  const PREFIXES = new Set(["fr", "bug", "gap", "m", "issue"]), STANDARDS = new Set(["utf", "sha", "md", "iso", "rfc", "gpt", "tls", "ssl", "aes", "rsa", "http", "ipv", "cp", "es"]);
  const SPACE = /[\t\n\v\f\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+/;
  const lowAscii = (s) => s.replace(/[A-Z]/g, (c) => c.toLowerCase()), firstLine = (s) => s.split("\n")[0].replace(/\r$/, "");
  const bare = (t) => t.replace(/^[^A-Za-z0-9._/]+|[^A-Za-z0-9]+$/g, ""), kebab = (t) => t.includes("-") && t.split("-").every((p) => /^[a-z0-9]+$/.test(p));
  const both = (a, b) => [...a].sort((x, y) => (x < y ? -1 : x > y ? 1 : 0)).filter((x) => b.has(x));

  function named(t) {
    const m = /^([A-Za-z]+)(.+)$/.exec(t); if (!m) return false;
    const [, word, rest] = m, low = lowAscii(word);
    return rest[0] === "-" ? /^[0-9]+$/.test(rest.slice(1)) && (PREFIXES.has(low) || (/^[A-Z]{2,10}$/.test(word) && !STANDARDS.has(low))) : word.length === 1 && low === "f" && /^[0-9]{2,4}$/.test(rest);
  }
  function pathLike(raw) {
    const t = raw.replace(/\\/g, "/");
    if (t.includes("//") || !t.includes("/") || !/^[A-Za-z0-9._/-]+$/.test(t)) return null;
    const name = t.slice(t.lastIndexOf("/") + 1), dot = name.lastIndexOf(".");
    return dot > 0 && /^[A-Za-z0-9]+$/.test(name.slice(dot + 1)) ? lowAscii(t.replace(/^(?:\.\/)+/, "")) : null;
  }
  function signals(text) {
    const ids = new Set(), paths = new Set(), words = new Set(); let afterId = false;
    for (const raw of text.split(SPACE)) {
      if (!raw) continue;
      const tok = bare(raw), p = pathLike(tok);
      if (named(tok)) ids.add(tok.toUpperCase());
      else if ((afterId || (raw.startsWith("`") && raw.replace(/[.,;:)]+$/, "").endsWith("`"))) && kebab(tok)) ids.add(tok);
      if (p) paths.add(p);
      afterId = lowAscii(raw) === "id:";
    }
    for (const piece of lowAscii(firstLine(text)).split(/[^a-z0-9_-]/)) {
      const w = piece.replace(/^[-_]+|[-_]+$/g, "");
      if (w.length >= 4 && !COMMON.has(w)) words.add(w);
    }
    return { ids, paths, words };
  }
  const kept = new Map();
  const signalsOf = (t) => { const key = `${t.title}\n${firstLine(t.prompt || "")}`, was = kept.get(t.id); if (was?.key === key) return was.signals; const made = signals(key); kept.set(t.id, { key, signals: made }); return made; };
  function overlap(title, prompt, tasks, parent) {
    const draft = signals(`${title}\n${prompt}`);
    if (!draft.ids.size && !draft.paths.size && draft.words.size < 3) return [];
    const hits = [];
    for (const t of tasks) {
      if (t.state === "done" || (parent && t.id === parent)) continue;
      const other = signalsOf(t), reasons = [], ids = both(draft.ids, other.ids), paths = both(draft.paths, other.paths), words = both(draft.words, other.words);
      let score = 0;
      if (ids.length) { reasons.push(ids.slice(0, 3).join(", ")); score += 10 * ids.length; }
      if (paths.length) { reasons.push(paths.slice(0, 2).join(", ")); score += 8 * paths.length; }
      if (words.length >= 3 && words.length * 2 >= Math.min(draft.words.size, other.words.size)) { reasons.push(`the words ${words.slice(0, 4).join(", ")}`); score += words.length; }
      if (score > 0) hits.push({ t, reasons, score });
    }
    hits.sort((a, b) => b.score - a.score || a.t.n - b.t.n);
    if (kept.size > tasks.length * 2 + 50) { const ids = new Set(tasks.map((t) => t.id)); for (const id of kept.keys()) if (!ids.has(id)) kept.delete(id); }
    return hits.slice(0, 3);
  }
  return { overlap, signals };
})();
