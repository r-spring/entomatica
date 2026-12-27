'use strict';
// F227, F216: the review editor against a stand-in for VS Code and a stand-in for entomatica.
// No editor, engine or provider session is started.
const test = require('node:test');
const assert = require('node:assert/strict');
const re = require('../review-editor.js');

const HEAD = 'b'.repeat(40);
const PATCH = [
  'diff --git a/a.txt b/a.txt',
  'index 1..2 100644',
  '--- a/a.txt',
  '+++ b/a.txt',
  '@@ -1,3 +1,3 @@',
  ' one',
  '-two',
  '+TWO',
  ' three',
  '',
].join('\n');

function summary(extra = {}) {
  return { from: 'a'.repeat(40), head: HEAD, label: 'First review \u00b7 full branch', patch: PATCH, clean: true, truncated: false, local: [], local_patch: '', notes: [], ...extra };
}

function harness({ diff = summary(), respond = () => undefined, models = [], tasks, onCli } = {}) {
  const calls = { cli: [], threads: [], clipboard: [], prompts: [], started: [], errors: [], changed: [] };
  let notes = [];
  let currentDiff = diff;
  let controller;
  let closeDoc;
  const providers = {};
  class Range { constructor(a, b, c, d) { this.start = { line: a, character: b }; this.end = { line: c, character: d }; } }
  class EventEmitter {
    constructor() { this.listeners = []; this.event = (fn) => { this.listeners.push(fn); return { dispose: () => { this.listeners = this.listeners.filter((l) => l !== fn); } }; }; }
    fire(value) { for (const fn of this.listeners) fn(value); }
    dispose() { this.listeners = []; }
  }
  const vscode = {
    Range,
    EventEmitter,
    CommentMode: { Preview: 1 },
    Uri: { parse: (s) => ({ toString: () => s }) },
    comments: {
      createCommentController: () => {
        controller = {
          createCommentThread(uri, range, comments) {
            const t = { uri, range, comments, disposed: false, dispose() { this.disposed = true; } };
            calls.threads.push(t);
            return t;
          },
          dispose() {},
        };
        return controller;
      },
    },
    workspace: {
      registerTextDocumentContentProvider: (scheme, p) => {
        providers[scheme] = p;
        if (p.onDidChange) p.onDidChange((uri) => calls.changed.push(uri.toString()));
        return { dispose() {} };
      },
      onDidCloseTextDocument: (fn) => { closeDoc = fn; return { dispose() {} }; },
      openTextDocument: async (uri) => {
        const text = providers[re.SCHEME].provideTextDocumentContent(uri);
        return { uri, getText: () => text, lineCount: text.split('\n').length };
      },
    },
    window: {
      activeTextEditor: undefined,
      showTextDocument: async (doc) => { vscode.window.activeTextEditor = { document: doc, selection: new Range(0, 0, 0, 0) }; },
      showInputBox: async (o) => { calls.prompts.push(o); return respond('input', o.prompt); },
      showInformationMessage: async (msg, ...rest) => respond('info', msg, ...rest),
      showWarningMessage: async (msg, ...rest) => respond('warn', msg, ...rest),
      showErrorMessage: async (msg) => { calls.errors.push(msg); },
      showQuickPick: async (items, o) => respond('pick', o.title, items),
    },
    env: { clipboard: { writeText: async (t) => { calls.clipboard.push(t); } } },
    commands: { registerCommand: (name, fn) => { (calls.commands ||= new Map()).set(name, fn); return { dispose() {} }; } },
  };
  const cli = async (args) => {
    calls.cli.push(args);
    if (onCli) { const override = await onCli(args); if (override !== undefined) return override; }
    const [, verb] = args;
    if (verb === 'diff') return JSON.stringify(currentDiff);
    if (verb === 'note' && args.includes('--remove')) {
      const target = Number(args[args.indexOf('--remove') + 1]);
      notes = notes.filter((n) => n.id !== target);
      return JSON.stringify({ notes });
    }
    if (verb === 'note') {
      const at = (k) => args[args.indexOf(k) + 1];
      notes.push({ id: notes.length + 1, file: at('--file'), line: Number(at('--line')), side: at('--side'), body: at('--text'), created_at: 1 });
      return JSON.stringify({ notes });
    }
    if (verb === 'notes' && args.includes('--message')) return 'Please address these review notes.\n\n1. a.txt L2 (new)\n> +TWO\nWhy?';
    if (verb === 'notes' && args.includes('--send')) { notes = []; return ''; }
    if (verb === 'mark') return '';
    if (verb === 'task') return JSON.stringify({ id: 9 });
    throw new Error('unexpected ' + args.join(' '));
  };
  const editor = re.createReviewEditor({ vscode, cli, models: async () => models, tasks: tasks && (() => tasks), start: async (id) => { calls.started.push(id); } });
  const select = (from, to = from) => { vscode.window.activeTextEditor.selection = new Range(from, 0, to, 0); };
  const setDiff = (next) => { currentDiff = next; };
  const closeDocument = (doc) => closeDoc(doc);
  const commentingRanges = (doc) => controller.commentingRangeProvider.provideCommentingRanges(doc);
  return { vscode, editor, calls, select, setDiff, closeDocument, commentingRanges, providers };
}

test('pure helpers: document text, locate a selection, and find a note again', () => {
  const { text, localStart } = re.reviewText(summary());
  const rows = text.split('\n');
  const plus = rows.indexOf('+TWO');
  assert.ok(localStart > plus);
  assert.deepEqual(re.locate(rows, plus, plus), { file: 'a.txt', line: 2, side: 'new' });
  assert.deepEqual(re.locate(rows, plus - 1, plus), { file: 'a.txt', line: 2, side: 'old' });
  assert.throws(() => re.locate(rows, rows.indexOf('--- a/a.txt'), plus), /single diff hunk/);
  assert.throws(() => re.locate(rows, 0, 0), /single diff hunk/);
  assert.equal(re.rowOf(rows, { file: 'a.txt', line: 2, side: 'new' }), plus);
  assert.equal(re.rowOf(rows, { file: 'a.txt', line: 2, side: 'old' }), plus - 1);
  assert.equal(re.rowOf(rows, { file: 'a.txt', line: 40, side: 'new' }), -1);
  assert.match(re.reviewText(summary({ clean: false })).text, /Mark reviewed requires a clean folder/);
});

test('addNote stores a note on the selected line and shows it as a thread', async () => {
  const h = harness({ respond: (kind) => (kind === 'input' ? '  Why?  ' : undefined) });
  const review = await h.editor.open(1, 'Edit a');
  h.select(review.rows.indexOf('+TWO'));
  const state = await h.editor.addNote();
  assert.deepEqual(h.calls.cli.at(-1), ['review', 'note', '1', '--file', 'a.txt', '--line', '2', '--side', 'new', '--text', 'Why?', '--json']);
  assert.equal(h.calls.prompts[0].prompt, 'a.txt L2 (new)');
  assert.equal(state.notes.length, 1);
  assert.equal(h.calls.threads.length, 1);
  assert.equal(h.calls.threads[0].range.start.line, review.rows.indexOf('+TWO'));
  // A header row is refused before anything is stored.
  h.select(review.rows.indexOf('--- a/a.txt'));
  await assert.rejects(h.editor.addNote(), /single diff hunk/);
  assert.equal(h.calls.cli.length, 2);
});

test('mark confirms, passes the reviewed head, and refuses an unclean review', async () => {
  let answer = 'Mark reviewed';
  const h = harness({ respond: (kind) => (kind === 'warn' ? answer : undefined) });
  await h.editor.open(1);
  assert.equal(await h.editor.mark(), true);
  assert.deepEqual(h.calls.cli.at(-1), ['review', 'mark', '1', '--rev', HEAD]);
  answer = undefined;
  assert.equal(await h.editor.mark(), false);
  assert.equal(h.calls.cli.filter((a) => a[1] === 'mark').length, 1);

  const dirty = harness({ diff: summary({ clean: false }), respond: () => 'Mark reviewed' });
  await dirty.editor.open(2);
  await assert.rejects(dirty.editor.mark(), /clean, untruncated/);
  assert.ok(!dirty.calls.cli.some((a) => a[1] === 'mark'));
});

test('preview copies or sends only on a click, and sending clears the threads', async () => {
  let action = 'Copy notes';
  const h = harness({ respond: (kind, msg, opts) => (kind === 'input' ? 'Why?' : opts && opts.modal ? action : undefined) });
  const review = await h.editor.open(1, 'Edit a');
  h.select(review.rows.indexOf('+TWO'));
  await h.editor.addNote();

  assert.equal(await h.editor.preview(), 'copied');
  assert.match(h.calls.clipboard[0], /> \+TWO/);
  assert.ok(!h.calls.cli.some((a) => a.includes('--send')));

  action = undefined;
  assert.equal(await h.editor.preview(), undefined);
  assert.ok(!h.calls.cli.some((a) => a.includes('--send')));

  action = 'Send to task';
  assert.equal(await h.editor.preview(), 'sent');
  assert.deepEqual(h.calls.cli.at(-1), ['review', 'notes', '1', '--send']);
  assert.ok(h.calls.threads.every((t) => t.disposed));
  assert.equal(review.busy, false);

  // The send command is the same confirmed preview.
  h.editor.register({ subscriptions: [] });
  action = undefined;
  await h.calls.commands.get(re.COMMANDS.send)();
  assert.equal(h.calls.cli.filter((a) => a.includes('--send')).length, 1);
});

test('Review diff with adds a read-only task after confirmation and never starts it unasked', async () => {
  const pick = { label: 'Model X', provider: 'claude', model: 'model-x' };
  let confirm = 'Add review task';
  let after;
  const h = harness({
    models: [pick],
    respond: (kind, msg, opts) => (kind === 'pick' ? pick : kind === 'info' && opts && opts.modal ? confirm : kind === 'info' ? after : undefined),
  });
  const added = await h.editor.diffWith(1, 'Edit a');
  assert.equal(added.id, 9);
  assert.deepEqual(h.calls.cli.at(-1), ['review', 'task', '1', '--provider', 'claude', '--model', 'model-x', '--json']);
  assert.deepEqual(h.calls.started, []);

  after = 'Start';
  await h.editor.diffWith(1, 'Edit a');
  assert.deepEqual(h.calls.started, [9]);

  confirm = undefined;
  const before = h.calls.cli.length;
  assert.equal(await h.editor.diffWith(1, 'Edit a'), undefined);
  assert.equal(h.calls.cli.length, before);

  const none = harness();
  await assert.rejects(none.editor.diffWith(1, 'Edit a'), /No model/);
});

test('From the command palette, which names no task, the person picks the task to review', async () => {
  const model = { label: 'Model X', provider: 'claude', model: 'model-x' };
  const h = harness({
    models: [model],
    tasks: [{ id: 4, title: 'Fix the nav', state: 'review' }],
    respond: (kind, title, items) => (kind === 'pick' ? (title === 'Which task?' ? items[0] : model) : kind === 'info' && items && items.modal ? 'Add review task' : undefined),
  });
  await h.editor.diffWith();
  assert.deepEqual(h.calls.cli.at(-1), ['review', 'task', '4', '--provider', 'claude', '--model', 'model-x', '--json']);
  assert.equal((await h.editor.open()).title, 'Fix the nav');
  assert.deepEqual(h.calls.cli.at(-1), ['review', 'diff', '4', '--json']);
  // With its document in front, that task is the one meant.
  await h.editor.diffWith();
  assert.equal(h.calls.cli.at(-1)[2], '4');
  await assert.rejects(harness({ tasks: [] }).editor.open(), /no diff to review/);
});

test('PATCH_CAP wording, CRLF localStart, C-quoted diffPath, reopen change event and commenting ranges', async () => {
  const truncated = re.reviewText(summary({ truncated: true, patch: PATCH.replace(/\n/g, '\r\n') }));
  assert.match(truncated.text, /4 MiB \(4194304 bytes\)/);
  assert.equal(truncated.text.split(/\r?\n/)[truncated.localStart], '# No local edits.');

  assert.equal(re.diffPath('"b/dir/tab\\tquote\\"slash\\\\\\303\\251.txt"'), 'dir/tab\tquote"slash\\\u00e9.txt');
  assert.equal(re.diffPath('/dev/null'), '');

  const h = harness();
  const first = await h.editor.open(1, 'Edit a');
  const ranges = h.commentingRanges(h.vscode.window.activeTextEditor.document);
  assert.equal(ranges.length, 1);
  assert.equal(ranges[0].start.line, first.rows.indexOf(' one'));
  assert.equal(ranges[0].end.line, first.rows.indexOf(' three'));

  assert.deepEqual(h.calls.changed, []);
  h.setDiff(summary({ clean: false, local: [{ state: 'M', path: 'a.txt' }], local_patch: PATCH }));
  await h.editor.open(1, 'Edit a');
  assert.deepEqual(h.calls.changed, [first.uri.toString()]);
  assert.match(h.vscode.window.activeTextEditor.document.getText(), /Local edits relative/);

  h.closeDocument(h.vscode.window.activeTextEditor.document);
  assert.equal(h.editor.reviews.size, 0);
  assert.ok(h.calls.threads.every((t) => t.disposed));
});

test('a lone carriage return inside a changed line does not move the notes below it', async () => {
  // The editor breaks a line at \r\n, \r and \n alike, git and the engine only at \n.
  const patch = ['diff --git a/a.txt b/a.txt', '--- a/a.txt', '+++ b/a.txt', '@@ -1,3 +1,3 @@', '-10%\r20%\r30%\r', '+10%\r90%\r', ' kept\r', '-two\r', '+TWO\r', ''].join('\n');
  const h = harness({ diff: summary({ patch, clean: false, local: [{ state: 'M', path: 'a.txt' }], local_patch: patch }), respond: (kind) => (kind === 'input' ? 'Why?' : undefined) });
  const review = await h.editor.open(1, 'Edit a');
  const shown = h.vscode.window.activeTextEditor.document.getText().split(/\r\n|\r|\n/);
  assert.deepEqual(shown, review.rows, 'a row of the review is a line of the document');
  assert.match(shown.join('\n'), /^\+10%.90%$/m);

  h.select(shown.indexOf('+TWO'));
  await h.editor.addNote();
  const args = h.calls.cli.at(-1);
  assert.deepEqual([args[args.indexOf('--file') + 1], args[args.indexOf('--line') + 1], args[args.indexOf('--side') + 1]], ['a.txt', '3', 'new']);
  assert.equal(h.calls.threads.at(-1).range.start.line, shown.indexOf('+TWO'));
});

test('changing the review document\u2019s language keeps the review and its notes', async () => {
  const h = harness({ diff: summary({ notes: [{ id: 1, file: 'a.txt', line: 2, side: 'new', body: 'Why?' }] }) });
  const review = await h.editor.open(1, 'Edit a');
  // VS Code says a document closed, then opened, when its language changes. It is still open.
  h.closeDocument({ ...h.vscode.window.activeTextEditor.document, isClosed: false });
  assert.equal(h.editor.reviews.get(review.uri.toString()), review);
  assert.equal(h.calls.threads.at(-1).disposed, false);
  h.closeDocument({ ...h.vscode.window.activeTextEditor.document, isClosed: true });
  assert.equal(h.editor.reviews.size, 0);
  assert.equal(h.calls.threads.at(-1).disposed, true);
});

test('a review opened twice at once, or closed while a note is saved, leaves no comment behind', async () => {
  const note = { id: 1, file: 'a.txt', line: 2, side: 'new', body: 'Why?' };
  const shownNow = (h) => h.calls.threads.filter((t) => !t.disposed).length;
  const twice = harness({ diff: summary({ notes: [note] }) });
  await Promise.all([twice.editor.open(1, 'Edit a'), twice.editor.open(1, 'Edit a')]);
  assert.equal(shownNow(twice), 1, 'the note shows once');

  let saved;
  const h = harness({
    respond: (kind) => (kind === 'input' ? 'Why?' : undefined),
    onCli: (args) => (args[1] === 'note' ? new Promise((resolve) => { saved = () => resolve(JSON.stringify({ notes: [note] })); }) : undefined),
  });
  const review = await h.editor.open(1, 'Edit a');
  h.select(review.rows.indexOf('+TWO'));
  const adding = h.editor.addNote();
  while (!saved) await new Promise((resolve) => setImmediate(resolve));
  h.closeDocument({ ...h.vscode.window.activeTextEditor.document, isClosed: true });
  saved();
  assert.equal((await adding).notes.length, 1, 'the note is stored all the same');
  assert.equal(shownNow(h), 0, 'nothing shows for a review that is no longer open');
});

test('saveFromReply guards busy/validation/failure and removeNote removes a note thread', async () => {
  let failSave = true;
  const h = harness({
    onCli: async (args) => { if (args[1] === 'note' && !args.includes('--remove') && failSave) throw new Error('boom'); },
  });
  const review = await h.editor.open(1, 'Edit a');
  const line = review.rows.indexOf('+TWO');
  const makeReply = (text) => {
    const thread = { uri: review.uri, range: new h.vscode.Range(line, 0, line, 0), disposed: false, dispose() { this.disposed = true; } };
    return { thread, text };
  };

  review.busy = true;
  const busyReply = makeReply('Note');
  await assert.rejects(h.editor.saveFromReply(busyReply), /already in progress/);
  assert.equal(busyReply.thread.disposed, false);
  review.busy = false;

  const emptyReply = makeReply('   ');
  assert.equal(await h.editor.saveFromReply(emptyReply), undefined);
  assert.equal(emptyReply.thread.disposed, true);

  const longReply = makeReply('x'.repeat(re.NOTE_CAP + 1));
  await assert.rejects(h.editor.saveFromReply(longReply), /at most 4000/);
  assert.equal(longReply.thread.disposed, false);

  const failingReply = makeReply('Valid note');
  await assert.rejects(h.editor.saveFromReply(failingReply), /boom/);
  assert.equal(failingReply.thread.disposed, false);

  failSave = false;
  const okReply = makeReply('Saved note');
  const saved = await h.editor.saveFromReply(okReply);
  assert.equal(okReply.thread.disposed, true);
  assert.equal(saved.notes.length, 1);

  const comment = h.calls.threads.at(-1).comments[0];
  const removed = await h.editor.removeNote(comment);
  assert.deepEqual(h.calls.cli.at(-1), ['review', 'note', '1', '--remove', '1', '--json']);
  assert.equal(removed.notes.length, 0);
  assert.equal(review.threads.length, 0);
});

test('a task reviewed at two commits has the same notes in both tabs, and one save at a time', async () => {
  const h = harness({ respond: (kind) => (kind === 'input' ? 'Why?' : undefined) });
  const first = await h.editor.open(1, 'Edit a');
  h.setDiff(summary({ head: 'c'.repeat(40) }));
  const second = await h.editor.open(1, 'Edit a');
  h.select(second.rows.indexOf('+TWO'));
  await h.editor.addNote();
  assert.deepEqual([first.threads.length, second.threads.length], [1, 1]);
  first.busy = true;
  await assert.rejects(h.editor.removeNote(second.threads[0]), /already in progress/);
  first.busy = false;
  await h.editor.removeNote(second.threads[0]);
  assert.deepEqual([first.threads.length, second.threads.length], [0, 0]);
  // A reply whose thread has no lines is refused in words, and the box has a button that saves it.
  await assert.rejects(h.editor.saveFromReply({ thread: { uri: second.uri, dispose() {} }, text: 'Note' }), /single diff hunk/);
  assert.equal(require('../package.json').contributes.menus['comments/commentThread/context'][0].command, re.COMMANDS.saveNote);
});
