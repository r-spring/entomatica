// Entomatica board page: does the task being typed on New task look like one still open? The same
// rule the command uses when a task is added, which then prints a note; here it is said earlier, in a
// quiet line under the title (card.js, paintAlike). It never stops a task from being added.
//
// SOURCE: src/alike.rs (the command's `overlap`, `signals`, `named`, `kebab`, `path_like` and its
// list of common words). Keep the two the same: a change to one is made to the other. That file's own
// source is `duplicateSignals` and `findDuplicateCards` in tools/board.js
// (r-spring/entomatical development/entomatica at 1a7e7f0, GNU GPL version 3, by its LICENSE file).
//
// Where this differs from src/alike.rs, and why:
// - The words are read as UTF-16, not as bytes. Every test below asks about ASCII letters, digits and
//   a few marks only, so a name, a path or a word is found the same either way.
// - Only the letters A to Z are lowered, as Rust's to_ascii_lowercase does; JavaScript's own
//   toLowerCase would also lower letters outside ASCII.
// - The draft's title is the one Add task sends: the title typed, or else the prompt's first line
//   that is not a handoff doc's marker. With no agent the prompt is not sent, so it is not read.
// - The tasks are the page's copy of the board, so a task added a moment ago elsewhere counts once
//   the board reaches the page.
// - Each open task's signals are kept until its title or its prompt's first line changes, so a key
//   press reads only the draft again.
const BoardAlike = (() => {
  // Words that say nothing about which piece of work is meant (COMMON in src/alike.rs).
  const COMMON = new Set("about after before board build card cards change check checks create doing done each edit entomatica entomatical extension feature file files finish from have into investigate issue just keep list make more need needs next only open plan prompt really review running session should show some start stop task tasks test tests that their them then there these they this through update using want when where which while with work working workspace write".split(" "));
  // The prefixes the original took in any case, and names with a number that are standards and models.
  const PREFIXES = new Set(["fr", "bug", "gap", "m", "issue"]);
  const STANDARDS = new Set(["utf", "sha", "md", "iso", "rfc", "gpt", "tls", "ssl", "aes", "rsa", "http", "ipv", "cp", "es"]);
  // Rust's split_whitespace: the Unicode White_Space characters.
  const SPACE = /[\t\n\v\f\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+/;
  const alnum = (c) => /^[A-Za-z0-9]$/.test(c);
  const lowAscii = (s) => s.replace(/[A-Z]/g, (c) => c.toLowerCase());
  const digits = (s) => s.length > 0 && /^[0-9]+$/.test(s);
  // The first line, as Rust's lines() gives it: up to a \n, without a \r before it.
  const firstLine = (s) => s.split("\n")[0].replace(/\r$/, "");

  // `F205`, `BUG-12`, `FR-09`, `PROJ-7`: a name people give one piece of work.
  function named(token) {
    const letters = (/^[A-Za-z]*/.exec(token) || [""])[0].length;
    const word = token.slice(0, letters), rest = token.slice(letters);
    if (!rest || letters === 0) return false;
    if (rest[0] === "-") {
      const low = lowAscii(word), capitals = /^[A-Z]+$/.test(word);
      return digits(rest.slice(1)) && (PREFIXES.has(low) || (capitals && letters >= 2 && letters <= 10 && !STANDARDS.has(low)));
    }
    return letters === 1 && (token[0] === "f" || token[0] === "F") && rest.length >= 2 && rest.length <= 4 && digits(rest);
  }
  // `some-plan-name`, as written between backticks or after "id:".
  const kebab = (token) => token.includes("-") && token.split("-").every((part) => part !== "" && /^[a-z0-9]+$/.test(part));
  // `src/board.rs`: a folder, a name and an ending, and not an address on the web.
  function pathLike(raw) {
    const token = raw.replace(/\\/g, "/");
    if (token.includes("//") || !token.includes("/")) return null;
    if (!/^[A-Za-z0-9._/-]+$/.test(token)) return null;
    const name = token.slice(token.lastIndexOf("/") + 1), dot = name.lastIndexOf(".");
    if (dot <= 0 || dot === name.length - 1 || !/^[A-Za-z0-9]+$/.test(name.slice(dot + 1))) return null;
    let trimmed = token;
    while (trimmed.startsWith("./")) trimmed = trimmed.slice(2);
    return lowAscii(trimmed);
  }
  // What surrounds a name or a path in a sentence is not part of it.
  function bare(token) {
    const chars = Array.from(token);
    let start = 0, end = chars.length;
    while (start < end && !(alnum(chars[start]) || chars[start] === "." || chars[start] === "_" || chars[start] === "/")) start += 1;
    while (end > start && !alnum(chars[end - 1])) end -= 1;
    return chars.slice(start, end).join("");
  }
  function signals(text) {
    const found = { ids: new Set(), paths: new Set(), words: new Set() };
    let afterId = false;
    for (const raw of text.split(SPACE)) {
      if (!raw) continue;
      const token = bare(raw);
      if (named(token)) found.ids.add(token.toUpperCase());
      else if ((afterId || (raw.startsWith("`") && raw.replace(/[.,;:)]+$/, "").endsWith("`"))) && kebab(token)) found.ids.add(token);
      const path = pathLike(token);
      if (path) found.paths.add(path);
      afterId = lowAscii(raw) === "id:";
    }
    // The words that count are the title's: a prompt's own words are too many to mean much.
    for (const piece of lowAscii(firstLine(text)).split(/[^a-z0-9_-]/)) {
      const word = piece.replace(/^[-_]+|[-_]+$/g, "");
      if (word.length >= 4 && !COMMON.has(word)) found.words.add(word);
    }
    return found;
  }
  // A set's members in the order Rust's BTreeSet keeps them: by their bytes, which for ASCII is by code unit.
  const sorted = (set) => [...set].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
  const both = (a, b) => sorted(a).filter((x) => b.has(x));

  const kept = new Map(); // task id -> { key, signals } of its title and its prompt's first line
  function signalsOf(t) {
    const key = `${t.title}\n${firstLine(t.prompt || "")}`, was = kept.get(t.id);
    if (was && was.key === key) return was.signals;
    const made = signals(key);
    kept.set(t.id, { key, signals: made });
    return made;
  }

  // The tasks still open that a new one looks like, most alike first, at most three: { t, reasons }.
  // `parent` is the task it is a subtask of, which it is expected to sound like.
  function overlap(title, prompt, tasks, parent) {
    const draft = signals(`${title}\n${prompt}`);
    if (!draft.ids.size && !draft.paths.size && draft.words.size < 3) return [];
    const hits = [];
    for (const t of tasks) {
      if (t.state === "done" || (parent && t.id === parent)) continue;
      const other = signalsOf(t), reasons = [];
      let score = 0;
      const ids = both(draft.ids, other.ids);
      if (ids.length) { reasons.push(ids.slice(0, 3).join(", ")); score += 10 * ids.length; }
      const paths = both(draft.paths, other.paths);
      if (paths.length) { reasons.push(paths.slice(0, 2).join(", ")); score += 8 * paths.length; }
      const words = both(draft.words, other.words), fewer = Math.min(draft.words.size, other.words.size);
      if (words.length >= 3 && words.length * 2 >= fewer) { reasons.push(`the words ${words.slice(0, 4).join(", ")}`); score += words.length; }
      if (score > 0) hits.push({ t, reasons, score });
    }
    hits.sort((a, b) => b.score - a.score || a.t.n - b.t.n);
    // Tasks gone from the board are let go.
    if (kept.size > tasks.length * 2 + 50) { const ids = new Set(tasks.map((t) => t.id)); for (const id of kept.keys()) if (!ids.has(id)) kept.delete(id); }
    return hits.slice(0, 3);
  }
  return { overlap, signals };
})();
