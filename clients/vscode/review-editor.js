'use strict';
// F227, F216: editor half of reviewing a task's diff (Sidebar 0.7.0, engine 0.21.0).
// Adapted from r-spring/entomatical (src/review-editor.ts, review-changes.ts `noteLocation`,
// branch development/entomatica at 1a7e7f0, GPL-3.0). Changed: notes & reviewed commit live in
// engine board fact `review`; unified walkDiff scanner; review.busy guarded across all async CLI ops.

const SCHEME = 'entomatica-review', NOTE_CAP = 4000, PATCH_CAP = 4 * 1024 * 1024, MAX_REVIEWS = 10;
const NOTE_ID_RE = /^[A-Za-z0-9._-]+$/;
const HUNK_RE = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/;
const C_ESC = { 0x74: 9, 0x6e: 10, 0x72: 13, 0x22: 34, 0x5c: 92, 0x61: 7, 0x62: 8, 0x66: 12, 0x76: 11 };
const MSG_OPEN = 'Open Since my last review on the task first.';
const MSG_BUSY = 'Finish the review action already in progress.';
const COMMANDS = Object.freeze({
  open: 'entomatica.review.open', addNote: 'entomatica.review.addNote', saveNote: 'entomatica.review.saveNote',
  removeNote: 'entomatica.review.removeNote', preview: 'entomatica.review.preview', send: 'entomatica.review.sendNotes',
  mark: 'entomatica.review.mark', diffWith: 'entomatica.review.diffWith',
});
const short = (rev) => String(rev || '').slice(0, 10);

function reviewText(summary) {
  const s = summary || {};
  const description = [
    `# ${s.label || 'Review'} \u00b7 ${short(s.from)} \u2192 ${short(s.head)}`,
    '# Select lines in one hunk, then Add review note. Preview review notes before sending them.',
    s.clean && !s.truncated ? '# Mark reviewed saves this commit for the next comparison.' : '# Mark reviewed requires a clean folder and an untruncated diff.',
    '# Committed changes',
    s.truncated ? `# WARNING \u00b7 A diff was truncated at 4 MiB (${PATCH_CAP} bytes).` : '',
    s.patch ? String(s.patch).replace(/\r?\n$/, '') : '# No committed changes.',
  ].filter(Boolean);
  const working = [
    s.clean ? '# No local edits.' : '# Local edits relative to the commit \u00b7 staged and unstaged combined',
    ...(s.local || []).map((e) => `# ${e.state} ${JSON.stringify(e.path)}${e.state === '??' ? ' (untracked, contents omitted)' : ''}`),
    s.local_patch ? String(s.local_patch).replace(/\r?\n$/, '') : '',
  ].filter(Boolean);
  const text = description.concat(working).join('\n').replace(/\r(?!\n)/g, '\u240d');
  return { text, localStart: description.join('\n').split(/\r?\n/).length };
}

function diffPath(raw) {
  let p = String(raw).replace(/\t$/, '');
  if (p === '/dev/null') return '';
  if (p.length >= 2 && p.startsWith('"') && p.endsWith('"')) {
    const bytes = Buffer.from(p.slice(1, -1), 'utf8'), out = [];
    for (let i = 0; i < bytes.length; i++) {
      if (bytes[i] === 0x5c && i + 1 < bytes.length) {
        const n = bytes[i + 1];
        if (Object.prototype.hasOwnProperty.call(C_ESC, n)) { out.push(C_ESC[n]); i++; continue; }
        const d2 = bytes[i + 2] - 0x30, d3 = bytes[i + 3] - 0x30;
        if (n >= 0x30 && n <= 0x33 && i + 3 < bytes.length && d2 >= 0 && d2 <= 7 && d3 >= 0 && d3 <= 7) { out.push((n - 0x30) * 64 + d2 * 8 + d3); i += 3; continue; }
      }
      out.push(bytes[i]);
    }
    p = Buffer.from(out).toString('utf8');
  }
  return p.replace(/^[ab]\//, '');
}

// Unified diff scanner shared by commentRanges, locate, and rowOf.
function walkDiff(rows, cb) {
  let oldFile = '', newFile = '', oldLine = 0, newLine = 0, inHunk = false, hasHeader = false, hunkRow = -1;
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i] ?? '';
    if (r.startsWith('diff --git ')) { oldFile = newFile = ''; inHunk = false; hasHeader = true; hunkRow = -1; continue; }
    const h = HUNK_RE.exec(r);
    if (h) { oldLine = Number(h[1]); newLine = Number(h[2]); inHunk = true; hunkRow = i; continue; }
    if (!inHunk) { if (r.startsWith('--- ')) oldFile = diffPath(r.slice(4)); else if (r.startsWith('+++ ')) newFile = diffPath(r.slice(4)); continue; }
    const sign = r[0];
    if (sign === '+' || sign === '-' || sign === ' ' || sign === '\\') {
      if (cb({ i, sign, oldFile, newFile, oldLine, newLine, hunkRow, hasHeader })) return;
      if (sign !== '\\') { if (sign !== '+') oldLine++; if (sign !== '-') newLine++; }
    } else { inHunk = false; hunkRow = -1; }
  }
}

function commentRanges(rows) {
  const ranges = []; let lastHunk = -1;
  walkDiff(rows, (s) => {
    if (s.sign === '\\') return false;
    if (ranges.length && ranges[ranges.length - 1][1] === s.i - 1 && lastHunk === s.hunkRow) ranges[ranges.length - 1][1] = s.i;
    else { ranges.push([s.i, s.i]); lastHunk = s.hunkRow; }
    return false;
  });
  return ranges;
}

function locate(rows, start, end) {
  const invalid = () => new Error('Select lines inside a single diff hunk.');
  if (start < 0 || end < start || end >= rows.length) throw invalid();
  let hunk = -1, count = 0, anchor = null;
  walkDiff(rows, (s) => {
    if (s.i > end) return true;
    if (s.i < start) return false;
    if (!s.hasHeader || (hunk >= 0 && s.hunkRow !== hunk)) { count = -1; return true; }
    hunk = s.hunkRow; count++;
    if (s.sign !== '\\' && !anchor) anchor = s.sign === '-' ? { file: s.oldFile, line: s.oldLine, side: 'old' } : { file: s.newFile || s.oldFile, line: s.newLine, side: 'new' };
    return false;
  });
  if (count !== end - start + 1 || !anchor || !anchor.file) throw invalid();
  return anchor;
}

function indexReviewRows(rows) {
  const ranges = [], rowIndex = new Map();
  let lastHunk = -1;
  walkDiff(rows, (s) => {
    if (s.sign === '\\') return false;
    if (ranges.length && ranges[ranges.length - 1][1] === s.i - 1 && lastHunk === s.hunkRow) ranges[ranges.length - 1][1] = s.i;
    else { ranges.push([s.i, s.i]); lastHunk = s.hunkRow; }
    if (s.sign === ' ' || s.sign === '-') {
      const k = `${s.oldFile}\0old\0${s.oldLine}`;
      if (!rowIndex.has(k)) rowIndex.set(k, s.i);
    }
    if (s.sign === ' ' || s.sign === '+') {
      const k = `${s.newFile}\0new\0${s.newLine}`;
      if (!rowIndex.has(k)) rowIndex.set(k, s.i);
    }
    return false;
  });
  return { ranges, rowIndex };
}

function rowOf(rows, note) {
  let found = -1;
  walkDiff(rows, (s) => {
    if (s.sign === '\\') return false;
    const onOld = note.side === 'old' && s.oldFile === note.file && s.oldLine === note.line;
    const onNew = note.side === 'new' && s.newFile === note.file && s.newLine === note.line;
    if ((s.sign === ' ' && (onOld || onNew)) || (s.sign === '-' && onOld) || (s.sign === '+' && onNew)) { found = s.i; return true; }
    return false;
  });
  return found;
}

function createReviewEditor({ vscode, cli, models, tasks, start }) {
  const reviews = new Map(), commentMeta = new WeakMap(), changed = new vscode.EventEmitter();
  const controller = vscode.comments.createCommentController('entomatica.review', 'Entomatica review');
  const reviewFor = (uri) => uri && reviews.get(uri.toString());
  const dropThreads = (r) => { for (const t of r.threads) t.dispose(); r.threads = []; };
  controller.commentingRangeProvider = { provideCommentingRanges: (doc) => reviewFor(doc.uri)?.ranges ?? [] };
  const disposables = [
    changed, controller,
    vscode.workspace.registerTextDocumentContentProvider(SCHEME, { onDidChange: changed.event, provideTextDocumentContent: (uri) => reviewFor(uri)?.text ?? '' }),
  ];
  const evictReview = (key) => {
    const review = reviews.get(key);
    if (review) { dropThreads(review); reviews.delete(key); }
  };
  if (typeof vscode.workspace.onDidCloseTextDocument === 'function') {
    disposables.push(vscode.workspace.onDidCloseTextDocument((doc) => {
      const key = doc?.uri?.toString();
      if (!key || !key.startsWith(`${SCHEME}:`) || doc.isClosed === false) return;
      evictReview(key);
    }));
  }
  if (typeof vscode.window?.tabGroups?.onDidChangeTabs === 'function') {
    disposables.push(vscode.window.tabGroups.onDidChangeTabs((ev) => {
      for (const tab of Array.isArray(ev?.closed) ? ev.closed : []) {
        const key = tab?.input?.uri?.toString?.();
        if (key && key.startsWith(`${SCHEME}:`)) evictReview(key);
      }
    }));
  }

  const json = async (args) => JSON.parse(await cli(args));
  const validateInput = (v) => (String(v).trim().length > NOTE_CAP ? `A note is at most ${NOTE_CAP} characters.` : undefined);
  // A task's review can be open at two commits. Its notes are the same ones, so one tab waits for the other and shows its changes.
  const sameTask = (review) => [...reviews.values()].filter((r) => r.id === review.id);
  const withBusy = async (review, fn) => { if (review.busy || sameTask(review).some((r) => r.busy)) throw new Error(MSG_BUSY); review.busy = true; try { return await fn(); } finally { review.busy = false; } };

  function showNotes(of, notes) {
    const review = reviewFor(of.uri);
    if (!review) return;
    dropThreads(review);
    review.notes = notes || [];
    for (const note of review.notes) {
      const row = review.rowIndex ? (review.rowIndex.get(`${note.file}\0${note.side}\0${note.line}`) ?? -1) : rowOf(review.rows, note);
      if (row < 0) continue;
      const comment = { body: note.body, mode: vscode.CommentMode.Preview, author: { name: `Note ${note.id} \u00b7 ${note.file} L${note.line} (${note.side})` }, contextValue: 'entomatica.reviewNote' };
      const thread = controller.createCommentThread(review.uri, new vscode.Range(row, 0, row, 0), [comment]);
      thread.canReply = false;
      commentMeta.set(comment, { review, noteId: note.id });
      commentMeta.set(thread, { review, noteId: note.id });
      review.threads.push(thread);
    }
  }

  const applyNotes = (review, state) => {
    for (const r of sameTask(review)) showNotes(r, state.notes);
    void vscode.window.setStatusBarMessage?.(`Entomatica \u00b7 ${(state.notes || []).length} review notes`, 4500);
    return state;
  };

  async function pickTask(placeHolder) {
    const offered = tasks ? tasks() : [];
    if (!offered.length) throw new Error('No task with a worktree of its own has run yet, so there is no diff to review.');
    return vscode.window.showQuickPick(offered.map((t) => ({ label: `#${t.id} ${t.title}`, description: t.state, id: t.id, title: t.title })), { title: 'Which task?', placeHolder });
  }

  async function open(id, title) {
    if (id === undefined) { const picked = await pickTask('Its diff opens as a read-only document.'); if (!picked) return undefined; ({ id, title } = picked); }
    const summary = await json(['review', 'diff', String(id), '--json']);
    const { text } = reviewText(summary), rows = text.split(/\r?\n/);
    const { ranges: rawRanges, rowIndex } = indexReviewRows(rows);
    const ranges = rawRanges.map(([a, b]) => new vscode.Range(a, 0, b, 0));
    const uri = vscode.Uri.parse(`${SCHEME}:/${id}/review-${String(summary.head || '').slice(0, 8)}.diff`);
    const old = reviewFor(uri);
    if (old) dropThreads(old);
    const review = { id: String(id), title: title || `#${id}`, summary, text, rows, rowIndex, ranges, uri, threads: [], notes: [], busy: false };
    reviews.delete(uri.toString());
    reviews.set(uri.toString(), review);
    while (reviews.size > MAX_REVIEWS) {
      const oldestKey = reviews.keys().next().value;
      if (oldestKey === uri.toString()) break;
      evictReview(oldestKey);
    }
    if (old) changed.fire(uri);
    await vscode.window.showTextDocument(await vscode.workspace.openTextDocument(uri), { preview: false });
    if (reviewFor(uri) === review) showNotes(review, summary.notes);
    return review;
  }

  function active() {
    const editor = vscode.window.activeTextEditor, review = editor && reviewFor(editor.document.uri);
    if (!review) throw new Error(MSG_OPEN);
    if (review.busy) throw new Error(MSG_BUSY);
    return { editor, review };
  }

  const save = (review, anchor, body) => withBusy(review, async () =>
    applyNotes(review, await json(['review', 'note', review.id, '--file', anchor.file, '--line', String(anchor.line), '--side', anchor.side, '--text', body, '--json'])));

  async function addNote() {
    const { editor, review } = active(), { start: from, end } = editor.selection;
    const anchor = locate(review.rows, from.line, end.character === 0 && end.line > from.line ? end.line - 1 : end.line);
    const body = (await vscode.window.showInputBox({ title: 'Add review note', prompt: `${anchor.file} L${anchor.line} (${anchor.side})`, validateInput }))?.trim();
    return body ? save(review, anchor, body) : undefined;
  }

  async function saveFromReply(reply) {
    const review = reply && reviewFor(reply.thread.uri);
    if (!review) throw new Error(MSG_OPEN);
    if (review.busy) throw new Error(MSG_BUSY);
    const body = String(reply.text || '').trim();
    if (!body) { reply.thread.dispose(); return undefined; }
    const problem = validateInput(body);
    if (problem) throw new Error(problem);
    let anchor;
    try { anchor = locate(review.rows, reply.thread.range?.start.line ?? -1, reply.thread.range?.end.line ?? -1); }
    catch (err) { reply.thread.dispose(); throw err; }
    let state;
    try { state = await save(review, anchor, body); }
    catch (err) { if (!reviewFor(reply.thread.uri)) reply.thread.dispose(); throw err; }
    reply.thread.dispose();
    return state;
  }

  async function removeNote(target) {
    const meta = target && typeof target === 'object' ? commentMeta.get(target) : undefined;
    let review = meta?.review, noteId = meta?.noteId;
    if (!review) {
      if (target && typeof target === 'object' && target.noteId !== undefined) { noteId = target.noteId; if (target.uri) review = reviewFor(target.uri); }
      else if (typeof target === 'number' || (typeof target === 'string' && target.trim())) noteId = target;
      if (!review) ({ review } = active());
    }
    if (review.busy) throw new Error(MSG_BUSY);
    const nid = noteId === undefined || noteId === null ? '' : String(noteId).trim();
    if (!nid || nid.startsWith('-') || !NOTE_ID_RE.test(nid)) throw new Error('Select a review note to remove.');
    return withBusy(review, async () => applyNotes(review, await json(['review', 'note', review.id, '--remove', nid, '--json'])));
  }

  async function preview() {
    const { review } = active();
    return withBusy(review, async () => {
      const text = await cli(['review', 'notes', review.id, '--message']);
      const action = await vscode.window.showInformationMessage(`Review notes for \u201c${review.title}\u201d`, { modal: true, detail: text }, 'Send to task', 'Copy notes');
      if (action === 'Copy notes') { await vscode.env.clipboard.writeText(text); return 'copied'; }
      if (action !== 'Send to task') return undefined;
      await cli(['review', 'notes', review.id, '--send']);
      for (const r of sameTask(review)) showNotes(r, []);
      void vscode.window.showInformationMessage(`Entomatica: sent review notes to \u201c${review.title}\u201d.`);
      return 'sent';
    });
  }

  async function mark() {
    const { review } = active(), s = review.summary;
    if (!s.clean || s.truncated) throw new Error('Only a clean, untruncated review can be marked. Commit any local work and reopen the review.');
    const ok = await vscode.window.showWarningMessage(`Mark ${short(s.head)} reviewed?`, { modal: true, detail: 'The next Since my last review starts from this commit. Nothing is approved, merged or changed in git.' }, 'Mark reviewed');
    if (ok !== 'Mark reviewed') return false;
    await withBusy(review, () => cli(['review', 'mark', review.id, '--rev', s.head]));
    void vscode.window.showInformationMessage(`Entomatica: marked ${short(s.head)} reviewed. Notes are kept until sent.`);
    return true;
  }

  async function diffWith(id, title) {
    if (id === undefined) {
      const from = reviewFor(vscode.window.activeTextEditor?.document.uri) || (await pickTask('Another model reviews its diff.'));
      if (!from) return undefined;
      ({ id, title } = from);
    }
    const choices = models ? await models() : [];
    if (!choices.length) throw new Error('No model is listed yet. Pick an agent in New task, which lists its models, then try again.');
    const pick = await vscode.window.showQuickPick(choices, { title: 'Review diff with\u2026', placeHolder: 'The review runs as its own read-only task, and starts only when you start it.' });
    if (!pick) return undefined;
    const ok = await vscode.window.showInformationMessage(`Add a read-only review task for \u201c${title || '#' + id}\u201d with ${pick.label}?`, {
      modal: true, detail: 'A new task appears on the board with the diff in its prompt and the Plan (read-only) permission. It does not start, approve or change anything until you start it.',
    }, 'Add review task');
    if (ok !== 'Add review task') return undefined;
    const args = ['review', 'task', String(id)];
    for (const k of ['provider', 'model', 'account', 'effort']) {
      if (pick[k]) {
        const val = String(pick[k]).trim();
        if (!val || val.startsWith('-') || /[\0\r\n]/.test(val)) throw new Error(`Invalid ${k} selection.`);
        args.push('--' + k, val);
      }
    }
    const added = await json([...args, '--json']);
    if (await vscode.window.showInformationMessage(`Added #${added.id}, a read-only review task. It has not started.`, ...(start ? ['Start'] : [])) === 'Start') await start(added.id);
    return added;
  }

  const arg = (a, k) => (a && typeof a === 'object' ? a[k] : k === 'id' ? a : undefined);
  function register(context) {
    const guard = (fn) => async (...a) => { try { return await fn(...a); } catch (e) { void vscode.window.showErrorMessage(`Entomatica: ${e.message || e}`); return undefined; } };
    for (const [name, fn] of [
      [COMMANDS.open, (a) => open(arg(a, 'id'), arg(a, 'title'))], [COMMANDS.addNote, addNote], [COMMANDS.saveNote, saveFromReply],
      [COMMANDS.removeNote, removeNote], [COMMANDS.preview, preview], [COMMANDS.send, preview], [COMMANDS.mark, mark],
      [COMMANDS.diffWith, (a) => diffWith(arg(a, 'id'), arg(a, 'title'))],
    ]) disposables.push(vscode.commands.registerCommand(name, guard(fn)));
    context?.subscriptions?.push({ dispose });
  }

  function dispose() { for (const r of reviews.values()) dropThreads(r); reviews.clear(); while (disposables.length) disposables.pop().dispose(); }
  return { open, addNote, saveFromReply, removeNote, preview, mark, diffWith, register, dispose, reviews };
}

module.exports = { SCHEME, COMMANDS, NOTE_CAP, PATCH_CAP, createReviewEditor, reviewText, diffPath, commentRanges, locate, rowOf };
