'use strict';
// F227, F216: the editor's half of reviewing a task's diff (Sidebar 0.7.0, engine 0.21.0).
// It opens `entomatica review diff ID --json` as a read-only document, adds line notes through a
// CommentController (stored by `entomatica review note`), previews them before they are sent with
// `entomatica review notes ID --send`, marks a clean commit reviewed with `review mark`, and adds a
// visible, read-only, unstarted review task with a chosen model through `review task`.
// Nothing here approves, merges, finishes or edits a file, and nothing is sent or started
// without a click in a modal.
//
// Adapted from the original app's review editor (src/review-editor.ts and
// review-changes.ts `noteLocation`, r-spring/entomatical development/entomatica at
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file): the document
// header, the single-hunk selection rule, the modal preview with Send and Copy, and the clean,
// untruncated requirement for Mark reviewed. Changed: the notes and the reviewed commit live in
// the engine's board (fact `review`) instead of the tab and workspace storage, a note anchors to
// one file line and side, notes show as comment threads, and "Review diff with…" (the original's
// board.ts createDiffReviewCard) adds a task through the engine and never starts it itself.
// No runtime dependencies: `vscode` and the command runner are passed in.

const SCHEME = 'entomatica-review';
const NOTE_CAP = 4000;
const PATCH_CAP = 4 * 1024 * 1024;
const COMMANDS = Object.freeze({
  open: 'entomatica.review.open',
  addNote: 'entomatica.review.addNote',
  saveNote: 'entomatica.review.saveNote',
  removeNote: 'entomatica.review.removeNote',
  preview: 'entomatica.review.preview',
  send: 'entomatica.review.sendNotes',
  mark: 'entomatica.review.mark',
  diffWith: 'entomatica.review.diffWith',
});

const short = (rev) => String(rev || '').slice(0, 10);

/** The read-only document for a review summary, and the row where its local edits begin. */
function reviewText(summary) {
  const s = summary || {};
  const description = [
    `# ${s.label || 'Review'} \u00b7 ${short(s.from)} \u2192 ${short(s.head)}`,
    '# Select lines in one hunk, then Add review note. Preview review notes before sending them.',
    s.clean && !s.truncated
      ? '# Mark reviewed saves this commit for the next comparison.'
      : '# Mark reviewed requires a clean folder and an untruncated diff.',
    '# Committed changes',
    s.truncated ? `# WARNING \u00b7 A diff was truncated at 4 MiB (${PATCH_CAP} bytes).` : '',
    s.patch ? String(s.patch).replace(/\r?\n$/, '') : '# No committed changes.',
  ].filter(Boolean);
  const working = [
    s.clean ? '# No local edits.' : '# Local edits relative to the commit \u00b7 staged and unstaged combined',
    ...(s.local || []).map((e) => `# ${e.state} ${JSON.stringify(e.path)}${e.state === '??' ? ' (untracked, contents omitted)' : ''}`),
    s.local_patch ? String(s.local_patch).replace(/\r?\n$/, '') : '',
  ].filter(Boolean);
  // The editor also breaks a line at a carriage return on its own, which git and the engine do not:
  // it is shown as a mark, so that a row here stays a line of the document.
  const text = description.concat(working).join('\n').replace(/\r(?!\n)/g, '\u240d');
  return { text, localStart: description.join('\n').split(/\r?\n/).length };
}

function unescapeCQuoted(inner) {
  const bytes = Buffer.from(inner, 'utf8');
  const out = [];
  const oct = (b) => (b >= 0x30 && b <= 0x37 ? b - 0x30 : -1);
  const simple = { 0x74: 0x09, 0x6e: 0x0a, 0x72: 0x0d, 0x22: 0x22, 0x5c: 0x5c, 0x61: 0x07, 0x62: 0x08, 0x66: 0x0c, 0x76: 0x0b };
  for (let i = 0; i < bytes.length; i++) {
    if (bytes[i] === 0x5c && i + 1 < bytes.length) {
      const next = bytes[i + 1];
      if (Object.prototype.hasOwnProperty.call(simple, next)) {
        out.push(simple[next]);
        i += 1;
        continue;
      }
      if (next >= 0x30 && next <= 0x33 && i + 3 < bytes.length) {
        const d2 = oct(bytes[i + 2]);
        const d3 = oct(bytes[i + 3]);
        if (d2 >= 0 && d3 >= 0) {
          out.push((next - 0x30) * 64 + d2 * 8 + d3);
          i += 3;
          continue;
        }
      }
    }
    out.push(bytes[i]);
  }
  return Buffer.from(out).toString('utf8');
}

function diffPath(raw) {
  let p = String(raw).replace(/\t$/, '');
  if (p === '/dev/null') return '';
  if (p.startsWith('"') && p.endsWith('"') && p.length >= 2) p = unescapeCQuoted(p.slice(1, -1));
  return p.replace(/^[ab]\//, '');
}

/** Contiguous [startLine, endLine] intervals inside diff hunks that accept line notes. */
function commentRanges(rows) {
  const ranges = [];
  let inHunk = false;
  let start = -1;
  const flush = (end) => {
    if (start >= 0) {
      ranges.push([start, end]);
      start = -1;
    }
  };
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i] ?? '';
    if (r.startsWith('diff --git ')) {
      flush(i - 1);
      inHunk = false;
      continue;
    }
    if (/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.test(r)) {
      flush(i - 1);
      inHunk = true;
      continue;
    }
    if (!inHunk) continue;
    const sign = r[0];
    if (sign === '+' || sign === '-' || sign === ' ') {
      if (start < 0) start = i;
    } else if (sign === '\\') {
      flush(i - 1);
    } else {
      flush(i - 1);
      inHunk = false;
    }
  }
  flush(rows.length - 1);
  return ranges;
}

/** The file, line and side of the first selected row. Headers and cross-hunk selections throw. */
function locate(rows, start, end) {
  const invalid = () => new Error('Select lines inside a single diff hunk.');
  const row = (n) => rows[n] ?? '';
  let hunk = start;
  while (hunk >= 0 && !row(hunk).startsWith('@@ ') && !row(hunk).startsWith('diff --git ')) hunk--;
  if (hunk < 0) throw invalid();
  const range = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(row(hunk));
  if (!range || start <= hunk) throw invalid();
  let header = hunk - 1;
  while (header >= 0 && !row(header).startsWith('diff --git ')) header--;
  if (header < 0) throw invalid();
  let oldFile = '';
  let newFile = '';
  for (let i = header + 1; i < hunk; i++) {
    if (row(i).startsWith('@@ ')) break;
    const m = /^(---|\+\+\+) (.*)$/.exec(row(i));
    if (m) m[1] === '---' ? (oldFile = diffPath(m[2])) : (newFile = diffPath(m[2]));
  }
  let old = Number(range[1]);
  let next = Number(range[2]);
  let anchor = null;
  for (let i = hunk + 1; i <= end; i++) {
    const sign = row(i)[0];
    if (sign === '\\') continue;
    if (sign !== '+' && sign !== '-' && sign !== ' ') throw invalid();
    if (i >= start && !anchor) {
      anchor = sign === '-' ? { file: oldFile, line: old, side: 'old' } : { file: newFile || oldFile, line: next, side: 'new' };
    }
    if (sign !== '+') old++;
    if (sign !== '-') next++;
  }
  if (!anchor || !anchor.file) throw invalid();
  return anchor;
}

/** The document row a stored note points at, or -1. */
function rowOf(rows, note) {
  let oldFile = '';
  let newFile = '';
  let old = 0;
  let next = 0;
  let inHunk = false;
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i];
    if (r.startsWith('diff --git ')) { oldFile = newFile = ''; inHunk = false; continue; }
    if (!inHunk && r.startsWith('--- ')) { oldFile = diffPath(r.slice(4)); continue; }
    if (!inHunk && r.startsWith('+++ ')) { newFile = diffPath(r.slice(4)); continue; }
    const h = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(r);
    if (h) { old = Number(h[1]); next = Number(h[2]); inHunk = true; continue; }
    if (!inHunk) continue;
    const onOld = note.side === 'old' && oldFile === note.file && old === note.line;
    const onNew = note.side === 'new' && newFile === note.file && next === note.line;
    const sign = r[0];
    if (sign === ' ') { if (onOld || onNew) return i; old++; next++; }
    else if (sign === '-') { if (onOld) return i; old++; }
    else if (sign === '+') { if (onNew) return i; next++; }
    else if (sign !== '\\') inHunk = false;
  }
  return -1;
}

/**
 * @param {{ vscode: any, cli: (args: string[]) => Promise<string>,
 *   models?: () => Promise<Array<{ label: string, description?: string, provider?: string, model?: string, account?: string, effort?: string }>>,
 *   tasks?: () => Array<{ id: number, title: string, state?: string }>,
 *   start?: (id: number) => Promise<unknown> }} deps
 */
function createReviewEditor({ vscode, cli, models, tasks, start }) {
  const reviews = new Map(); // document uri -> { id, title, summary, rows, ranges, uri, threads, notes, busy }
  const commentMeta = new WeakMap(); // Comment or CommentThread -> { review, noteId }
  const disposables = [];
  const changed = new vscode.EventEmitter();
  disposables.push(changed);
  const controller = vscode.comments.createCommentController('entomatica.review', 'Entomatica review');
  controller.commentingRangeProvider = {
    provideCommentingRanges: (doc) => reviews.get(doc.uri.toString())?.ranges ?? [],
  };
  disposables.push(controller);
  disposables.push(vscode.workspace.registerTextDocumentContentProvider(SCHEME, {
    onDidChange: changed.event,
    provideTextDocumentContent: (uri) => reviews.get(uri.toString())?.text ?? '',
  }));
  if (typeof vscode.workspace.onDidCloseTextDocument === 'function') {
    disposables.push(vscode.workspace.onDidCloseTextDocument((doc) => {
      const key = doc && doc.uri && doc.uri.toString();
      if (!key || !key.startsWith(`${SCHEME}:`)) return;
      if (doc.isClosed === false) return; // Only its language changed, which VS Code also reports here.
      const review = reviews.get(key);
      if (!review) return;
      for (const t of review.threads) t.dispose();
      reviews.delete(key);
    }));
  }

  const json = async (args) => JSON.parse(await cli(args));

  // On the review its document shows now: `of` may have been closed, or opened again, meanwhile.
  function showNotes(of, notes) {
    const review = reviews.get(of.uri.toString());
    if (!review) return;
    for (const t of review.threads) t.dispose();
    review.threads = [];
    review.notes = notes || [];
    for (const note of review.notes) {
      const row = rowOf(review.rows, note);
      if (row < 0) continue;
      const comment = {
        body: note.body,
        mode: vscode.CommentMode.Preview,
        author: { name: `Note ${note.id} \u00b7 ${note.file} L${note.line} (${note.side})` },
        contextValue: 'entomatica.reviewNote',
      };
      const thread = controller.createCommentThread(review.uri, new vscode.Range(row, 0, row, 0), [comment]);
      thread.canReply = false;
      commentMeta.set(comment, { review, noteId: note.id });
      commentMeta.set(thread, { review, noteId: note.id });
      review.threads.push(thread);
    }
  }

  // Run from the command palette, a command names no task: the person picks one.
  async function pickTask(placeHolder) {
    const offered = tasks ? tasks() : [];
    if (!offered.length) throw new Error('No task with a worktree of its own has run yet, so there is no diff to review.');
    const picked = await vscode.window.showQuickPick(
      offered.map((t) => ({ label: `#${t.id} ${t.title}`, description: t.state, id: t.id, title: t.title })), { title: 'Which task?', placeHolder });
    return picked;
  }

  async function open(id, title) {
    if (id === undefined) {
      const picked = await pickTask('Its diff opens as a read-only document.');
      if (!picked) return undefined;
      ({ id, title } = picked);
    }
    const summary = await json(['review', 'diff', String(id), '--json']);
    const { text } = reviewText(summary);
    const rows = text.split(/\r?\n/);
    const ranges = commentRanges(rows).map(([a, b]) => new vscode.Range(a, 0, b, 0));
    const uri = vscode.Uri.parse(`${SCHEME}:/${id}/review-${String(summary.head || '').slice(0, 8)}.diff`);
    const old = reviews.get(uri.toString());
    if (old) for (const t of old.threads) t.dispose();
    const review = { id: String(id), title: title || `#${id}`, summary, text, rows, ranges, uri, threads: [], notes: [], busy: false };
    reviews.set(uri.toString(), review);
    if (old) changed.fire(uri);
    const doc = await vscode.workspace.openTextDocument(uri);
    await vscode.window.showTextDocument(doc, { preview: false });
    if (reviews.get(uri.toString()) === review) showNotes(review, summary.notes);
    return review;
  }

  function active() {
    const editor = vscode.window.activeTextEditor;
    const review = editor && reviews.get(editor.document.uri.toString());
    if (!review) throw new Error('Open Since my last review on the task first.');
    if (review.busy) throw new Error('Finish the review action already in progress.');
    return { editor, review };
  }

  async function save(review, anchor, body) {
    const state = await json(['review', 'note', review.id, '--file', anchor.file, '--line', String(anchor.line),
      '--side', anchor.side, '--text', body, '--json']);
    showNotes(review, state.notes);
    void vscode.window.setStatusBarMessage?.(`Entomatica \u00b7 ${(state.notes || []).length} review notes`, 4500);
    return state;
  }

  const validateInput = (v) => (String(v).trim().length > NOTE_CAP ? `A note is at most ${NOTE_CAP} characters.` : undefined);

  async function addNote() {
    const { editor, review } = active();
    const { start: from, end } = editor.selection;
    const last = end.character === 0 && end.line > from.line ? end.line - 1 : end.line;
    const anchor = locate(review.rows, from.line, last);
    const body = (await vscode.window.showInputBox({
      title: 'Add review note', prompt: `${anchor.file} L${anchor.line} (${anchor.side})`, validateInput,
    }))?.trim();
    if (!body) return undefined;
    return save(review, anchor, body);
  }

  /** The comment widget's Save: a CommentReply `{ thread, text }`. */
  async function saveFromReply(reply) {
    const review = reply && reviews.get(reply.thread.uri.toString());
    if (!review) throw new Error('Open Since my last review on the task first.');
    if (review.busy) throw new Error('Finish the review action already in progress.');
    const body = String(reply.text || '').trim();
    if (!body) {
      reply.thread.dispose();
      return undefined;
    }
    const problem = validateInput(body);
    if (problem) throw new Error(problem);
    const anchor = locate(review.rows, reply.thread.range.start.line, reply.thread.range.end.line);
    const state = await save(review, anchor, body);
    reply.thread.dispose();
    return state;
  }

  /** Removes a stored review note from a Comment/CommentThread, `{ noteId, uri? }`, or note id. */
  async function removeNote(target) {
    const meta = target && typeof target === 'object' ? commentMeta.get(target) : undefined;
    let review = meta && meta.review;
    let noteId = meta && meta.noteId;
    if (!review) {
      if (target && typeof target === 'object' && target.noteId !== undefined) {
        noteId = target.noteId;
        if (target.uri) review = reviews.get(target.uri.toString());
      } else if (typeof target === 'number' || (typeof target === 'string' && target.trim())) {
        noteId = target;
      }
      if (!review) ({ review } = active());
    }
    if (review.busy) throw new Error('Finish the review action already in progress.');
    if (noteId === undefined || noteId === null || String(noteId).trim() === '') {
      throw new Error('Select a review note to remove.');
    }
    const state = await json(['review', 'note', review.id, '--remove', String(noteId), '--json']);
    showNotes(review, state.notes);
    void vscode.window.setStatusBarMessage?.(`Entomatica \u00b7 ${(state.notes || []).length} review notes`, 4500);
    return state;
  }

  async function preview() {
    const { review } = active();
    review.busy = true;
    try {
      // The engine refuses an empty batch, a note no longer on a diff line and an over-long batch.
      const text = await cli(['review', 'notes', review.id, '--message']);
      const action = await vscode.window.showInformationMessage(`Review notes for \u201c${review.title}\u201d`,
        { modal: true, detail: text }, 'Send to task', 'Copy notes');
      if (action === 'Copy notes') { await vscode.env.clipboard.writeText(text); return 'copied'; }
      if (action !== 'Send to task') return undefined;
      await cli(['review', 'notes', review.id, '--send']);
      showNotes(review, []);
      void vscode.window.showInformationMessage(`Entomatica: sent review notes to \u201c${review.title}\u201d.`);
      return 'sent';
    } finally {
      review.busy = false;
    }
  }

  async function mark() {
    const { review } = active();
    const s = review.summary;
    if (!s.clean || s.truncated) throw new Error('Only a clean, untruncated review can be marked. Commit any local work and reopen the review.');
    const ok = await vscode.window.showWarningMessage(`Mark ${short(s.head)} reviewed?`, {
      modal: true,
      detail: 'The next Since my last review starts from this commit. Nothing is approved, merged or changed in git.',
    }, 'Mark reviewed');
    if (ok !== 'Mark reviewed') return false;
    review.busy = true;
    try {
      // --rev makes the engine refuse if the task moved on since this tab was opened.
      await cli(['review', 'mark', review.id, '--rev', s.head]);
    } finally {
      review.busy = false;
    }
    void vscode.window.showInformationMessage(`Entomatica: marked ${short(s.head)} reviewed. Notes are kept until sent.`);
    return true;
  }

  async function diffWith(id, title) {
    if (id === undefined) {
      const editor = vscode.window.activeTextEditor;
      const from = (editor && reviews.get(editor.document.uri.toString())) || (await pickTask('Another model reviews its diff.'));
      if (!from) return undefined;
      ({ id, title } = from);
    }
    const choices = models ? await models() : [];
    if (!choices.length) throw new Error('No model is listed yet. Pick an agent in New task, which lists its models, then try again.');
    const pick = await vscode.window.showQuickPick(choices, {
      title: 'Review diff with\u2026',
      placeHolder: 'The review runs as its own read-only task, and starts only when you start it.',
    });
    if (!pick) return undefined;
    const ok = await vscode.window.showInformationMessage(
      `Add a read-only review task for \u201c${title || '#' + id}\u201d with ${pick.label}?`,
      { modal: true, detail: 'A new task appears on the board with the diff in its prompt and the Plan (read-only) permission. It does not start, approve or change anything until you start it.' },
      'Add review task');
    if (ok !== 'Add review task') return undefined;
    const args = ['review', 'task', String(id)];
    for (const key of ['provider', 'model', 'account', 'effort']) if (pick[key]) args.push('--' + key, String(pick[key]));
    args.push('--json');
    const added = await json(args);
    const choice = await vscode.window.showInformationMessage(
      `Added #${added.id}, a read-only review task. It has not started.`, ...(start ? ['Start'] : []));
    if (choice === 'Start') await start(added.id);
    return added;
  }

  const idOf = (arg) => (arg && typeof arg === 'object' ? arg.id : arg);
  const titleOf = (arg) => (arg && typeof arg === 'object' ? arg.title : undefined);

  function register(context) {
    const guard = (fn) => async (...args) => {
      try { return await fn(...args); } catch (e) { void vscode.window.showErrorMessage(`Entomatica: ${e.message || e}`); return undefined; }
    };
    const table = [
      [COMMANDS.open, (arg) => open(idOf(arg), titleOf(arg))],
      [COMMANDS.addNote, addNote],
      [COMMANDS.saveNote, saveFromReply],
      [COMMANDS.removeNote, removeNote],
      [COMMANDS.preview, preview],
      [COMMANDS.send, preview], // Sending always goes through the preview's confirmation.
      [COMMANDS.mark, mark],
      [COMMANDS.diffWith, (arg) => diffWith(idOf(arg), titleOf(arg))],
    ];
    for (const [name, fn] of table) disposables.push(vscode.commands.registerCommand(name, guard(fn)));
    if (context && context.subscriptions) context.subscriptions.push({ dispose });
  }

  function dispose() {
    for (const review of reviews.values()) for (const t of review.threads) t.dispose();
    reviews.clear();
    while (disposables.length) disposables.pop().dispose();
  }

  return { open, addNote, saveFromReply, removeNote, preview, mark, diffWith, register, dispose, reviews };
}

module.exports = { SCHEME, COMMANDS, NOTE_CAP, PATCH_CAP, createReviewEditor, reviewText, diffPath, commentRanges, locate, rowOf };
