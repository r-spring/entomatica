'use strict';
// Long Horizon, an experimental part of the New task form, off unless the setting
// entomatica.experimental.longHorizon is on. From a draft it proposes a short test-case plan by fixed
// rules (no model is called), which the person edits and attaches to the prompt; on a click it can
// queue a research question, or save a small numeric check, as one small file in the local inbox of
// the LongHoriZen research tool (~/.longhorizen/inbox); and a task that carried a test case leaves one
// anonymous outcome receipt in ~/.longhorizen/outcomes once it is finished, merged, marked done, has
// its worktree removed or is deleted. Its catalog (~/.longhorizen/catalog-v1.json) is only read. No
// prompt text, title, path or address is ever written: only the enumerated labels, the question the
// person typed, and numbers. This module has no editor in it.
//
// Adapted from the original app's Long Horizon module: src/long-horizon.ts,
// r-spring/entomatical development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL
// version 3 (its LICENSE file). Changed:
// - written in plain JavaScript, without its types;
// - a file is written whole under a temporary name and then linked to its own name, so it is never
//   written over a file that is there: a retried request with the same id finds its file and is done
//   (the original renamed over it);
// - the outcome receipt (writeLongHorizonOutcome) is made from a task as this board's snapshot shows
//   it, and differs in three ways, each said where it is written: its `source` is "entomatica", never
//   "entomatical", since that names the other app and a receipt from here must not be counted with
//   its results; a task here is a number, and two projects can both have a task #3, so the card's code,
//   which is also the file's name, is entomatica-<project hash>-<number>, and its parent's the same
//   way; and the fields this board does not have (judged, usage_runs, tokens_measured, served_model,
//   turns, a strict profile) are written as the original writes them when it has nothing;
// - a record kept on the board for a task (parseHorizonRecord) is checked again whenever it is read,
//   since a board's preferences can be written by anyone who can write the board.

const crypto = require('crypto');
const fs = require('fs');
const os = require('os');
const path = require('path');

const HORIZON_PREFIX = '\n\n[Long Horizon v1]\n';
const HORIZON_SUFFIX = '\n[/Long Horizon]';
// What a receipt names as its maker. Never "entomatical": that is the other app.
const SOURCE = 'entomatica';

// Draft text stays in the composer. Only these enumerated labels and an optional note ID can accompany a question.
const horizonChoices = {
  family: ['texture', 'mesh', 'motion', 'browser', 'import', 'build', 'validation', 'research', 'reporting', 'design', 'launcher', 'general'],
  operation: ['diagnose', 'validate', 'critique', 'test', 'synthesize', 'transform', 'generate'],
  complexity: [1, 2, 3, 4, 5],
  difficulty: [1, 2, 3, 4, 5],
  role: ['unknown', 'coordinator', 'delegated', 'standalone'],
  sources: ['unknown', 'single', 'join'],
};
// How a task came to its end, as the original names them.
const RESOLUTIONS = ['finished', 'merged', 'done', 'cancelled', 'discarded'];

function defaultHorizonDir() {
  return path.join(os.homedir(), '.longhorizen');
}

function horizonResumeCommand(live) {
  return 'python -B hub.py --project longhorizen pending' + (live ? ' --live' : '');
}

function longHorizonClass(text) {
  const rules = [
    [/\b(textures?|normal maps?|roughness|materials?)\b/i, 'texture', 'Check imports, dimensions, seams and rounding on a fresh input.'],
    [/\b(mesh|meshes|vertices|topology|geometry)\b/i, 'mesh', 'Check winding, open edges and valid shapes as well as rejected ones.'],
    [/\b(animation|motion|clock|movement|timing|physics|each tick first adds)\b/i, 'motion', 'Check units, endpoint and wraparound against a reference.'],
    [/\b(browser|playwright|webview|website|ui|button|layout)\b/i, 'browser', 'Check the primary interaction, empty state, keyboard path and existing behavior.'],
    [/\b(import|ingest|migrate|migration)\b/i, 'import', 'Compare before and after counts, duplicates, missing data and repeated input.'],
    [/\b(build|compiler|compile|ci|pipeline)\b/i, 'build', 'Distinguish a fresh result from stale output and account for earlier errors.'],
    [/\b(validate|validation|parser?|check|schema|verify|records, \d+ are missing\. How many are present)\b/i, 'validation', 'Distinguish a valid input from a boundary case, a missing field and an invalid input.'],
    [/\b(research|investigate|sources?|citations?|compare)\b/i, 'research', 'Map claims to sources and identify conflicting or missing evidence.'],
    [/\b(report|analy[sz]e|data|statistics|cards)\b/i, 'reporting', 'Reconcile denominators, exclusions and unknowns with the source records.'],
    [/\b(design|creative|write|redesign|draft|story|critique)\b/i, 'design', 'Check audience, constraints and an alternative against the same rubric.'],
  ];
  const match = rules.find(([pattern]) => pattern.test(text));
  const family = match ? match[1] : 'general';
  const operation = /\b(fix|debug|diagnose|troubleshoot)\b/i.test(text) ? 'diagnose'
    : /\b(check|audit|verify|validate)\b/i.test(text) ? 'validate'
    : /\b(review|critique)\b/i.test(text) ? 'critique'
    : /\b(test|tests)\b/i.test(text) ? 'test'
    : /\b(compare|research|analy[sz]e|summari[sz]e)\b/i.test(text) ? 'synthesize'
    : /\b(convert|migrate|update|edit|refactor)\b/i.test(text) ? 'transform' : 'generate';
  const c = /\b(distributed|cross-machine|multi-host)\b/i.test(text) ? 5
    : /\b(pipeline|end.to.end|integration)\b/i.test(text) ? 4
    : /\b(modules|repositories|across|multiple files)\b/i.test(text) ? 3
    : /\b(typo|rename|single line)\b/i.test(text) ? 1 : 2;
  const d = family === 'research' ? 5 : family === 'design' ? 4
    : operation === 'diagnose' ? 3 : c === 1 ? 1 : 2;
  const sources = /\b(reconcile|join|crosswalk|counterparts|relocated)\b/i.test(text) ? 'join'
    : /\bsingle\b/i.test(text) ? 'single' : 'unknown';
  return {
    bucket: { family, operation, complexity: c, difficulty: d, sources, role: 'unknown' },
    boundaries: new Map(rules.map(([, name, boundary]) => [name, boundary])),
  };
}

function horizonSelection(inferred, selection) {
  if (selection === undefined) return inferred;
  if (!selection || typeof selection !== 'object') throw new Error('Invalid class');
  for (const [key, choices] of Object.entries(horizonChoices)) {
    if (!choices.includes(selection[key])) throw new Error('Invalid class');
  }
  return {
    family: String(selection.family),
    operation: String(selection.operation),
    complexity: Number(selection.complexity),
    difficulty: Number(selection.difficulty),
    sources: String(selection.sources),
    role: String(selection.role),
  };
}

async function longHorizonPlan(text, selection, baseDir = defaultHorizonDir()) {
  const inferred = longHorizonClass(text);
  const bucket = horizonSelection(inferred.bucket, selection);
  const boundary = inferred.boundaries.get(bucket.family);
  const { family, operation, complexity: c, difficulty: d } = bucket;
  let advisory = 'No recent routing evidence for this draft.';
  let evidence = 'No usable local catalog';
  let pending = 0;
  let livePending = 0;
  let comparison = 'Compare Luna Low and Terra Low on one fresh, identical example.';
  let advisorySnapshot;
  try {
    const file = path.join(baseDir, 'catalog-v1.json');
    const snapshot = JSON.parse(await fs.promises.readFile(file, 'utf8'));
    const row = snapshot && snapshot.buckets ? snapshot.buckets[family + '/' + c + '/' + d] : undefined;
    const elapsed = Date.now() - Date.parse(snapshot.generated);
    const fresh = snapshot.version === 1 && elapsed >= 0 && elapsed < 24 * 3600000;
    if (!fresh) return finishPlan();
    advisorySnapshot = {
      ...(typeof snapshot.policy === 'string' ? { policy: snapshot.policy } : {}),
      ...(Number.isSafeInteger(snapshot.through) ? { through: snapshot.through } : {}),
    };
    if (Number.isSafeInteger(snapshot.pending) && snapshot.pending > 0) pending = snapshot.pending;
    if (Number.isSafeInteger(snapshot.pending_live) && snapshot.pending_live > 0) livePending = snapshot.pending_live;
    const stamp = new Date(snapshot.generated).toISOString().slice(0, 10);
    if (!row) evidence = 'No matching family and scores on ' + stamp;
    if (row && [row.starts, row.passes, row.measured, row.comparisons]
        .every((n) => Number.isSafeInteger(n) && n >= 0) && row.passes <= row.starts && row.measured <= row.starts) {
      evidence = stamp + ' family totals across operations · ' + row.passes + '/' + row.starts
        + ' first passes, ' + row.measured + ' with time and tokens, ' + row.comparisons + ' comparison answers';
      if (snapshot.policy === 'shadow-3') {
        const scoped = row.scopes ? row.scopes[[operation, bucket.role, bucket.sources].join('/')] : undefined;
        const pick = scoped ? scoped.suggestion : undefined;
        const recovery = pick ? pick.recovery : undefined;
        const plausible = pick && ['gpt-6-luna', 'gpt-6.1-terra', 'gpt-6.2-sol'].includes(pick.model)
          && ['low', 'medium', 'high', 'xhigh', 'max', 'ultra'].includes(pick.effort)
          && Number.isSafeInteger(pick.tokens_per_accept) && pick.tokens_per_accept > 0
          && Number.isSafeInteger(scoped.starts) && scoped.starts <= row.starts
          && Number.isSafeInteger(pick.task_starts) && pick.task_starts <= scoped.starts
          && Number.isSafeInteger(pick.starts) && pick.starts >= 5 && pick.starts <= pick.task_starts
          && Number.isSafeInteger(pick.linked_tasks) && pick.linked_tasks === pick.task_starts - pick.starts
          && Number.isSafeInteger(pick.unlinked_tasks) && pick.unlinked_tasks >= 0 && pick.unlinked_tasks <= pick.starts
          && Number.isSafeInteger(pick.passed) && pick.passed >= 0 && pick.passed <= pick.starts
          && Number.isFinite(pick.estimated_pass) && pick.estimated_pass >= 0.7 && pick.estimated_pass <= 1
          && Number.isSafeInteger(pick.excluded_tasks) && pick.excluded_tasks >= 0
          && recovery && recovery.units === pick.starts && recovery.reviewed === pick.starts
          && recovery.metered === pick.starts && recovery.metered_retries === recovery.retried
          && Number.isSafeInteger(recovery.retried) && recovery.retried >= 0 && recovery.retried <= pick.starts
          && Number.isSafeInteger(recovery.before_first_tokens) && recovery.before_first_tokens >= 0
          && Number.isSafeInteger(recovery.followup_tokens) && recovery.followup_tokens >= 0
          && Number.isSafeInteger(recovery.first_tokens) && recovery.first_tokens > 0
          && (recovery.retried === 0 ? recovery.followup_tokens === 0
            : Number.isFinite(recovery.mean_when_retried) && recovery.mean_when_retried >= 0)
          && !pick.hold;
        const holds = {
          'incomplete cost or review': 'Cost or review data is incomplete.',
          'below quality floor': 'The first-pass estimate is below the quality threshold.',
          'sparse evidence': 'Too few comparable starts after grouping related tasks.',
          'unknown setting': 'The worker setting is missing.',
          'incomplete linked work': 'Related work is awaiting a scored result.',
          'partial objective': 'Related tasks span different settings or classes. No complete match.',
          'critical error requires review': 'A critical error needs review.',
          'reopened task requires review': 'Reopened work needs review.',
          'mixed profiles': 'The recorded worker profiles differ.',
          'unsupported setting': 'The recorded worker setting is unavailable.',
          'incomplete class labels': 'Class or profile labels are incomplete.',
          'manual decision': 'This class requires a manual decision.',
        };
        if (bucket.role === 'unknown' || bucket.sources === 'unknown') {
          advisory = 'Select a role and source type for a matched estimate.';
          advisorySnapshot.holdReason = 'incomplete class labels';
        } else if (plausible) {
          advisorySnapshot.model = pick.model;
          advisorySnapshot.effort = pick.effort;
          advisory = 'Matched estimate · ' + pick.model + ' ' + pick.effort + ' · ' + pick.passed + '/' + pick.starts
            + ' first passes after grouping · ' + (pick.starts >= 30 ? 'larger sample' : 'small sample')
            + (pick.linked_tasks ? ' · ' + pick.linked_tasks + ' related tasks grouped' : '')
            + (pick.unlinked_tasks ? ' · ' + pick.unlinked_tasks + ' without a parent or input key' : '')
            + ' · ' + pick.tokens_per_accept + ' tokens per acceptance'
            + ' · ' + recovery.retried + '/' + pick.starts + ' needed another attempt'
            + (recovery.retried ? ' averaging ' + Math.round(recovery.mean_when_retried) + ' extra tokens' : '')
            + (recovery.before_first_tokens ? ' · ' + recovery.before_first_tokens + ' tokens on earlier interruptions' : '')
            + (pick.excluded_tasks ? ' · ' + pick.excluded_tasks + ' tasks excluded to keep objectives whole' : '') + '.'
            + ' Your settings stay unchanged.';
        } else {
          const known = scoped && Object.prototype.hasOwnProperty.call(holds, scoped.reason);
          advisorySnapshot.holdReason = known ? String(scoped.reason) : 'no matching scope';
          advisory = known ? holds[scoped.reason] : 'No recent matching operation, role and source type.';
        }
      }
      if (row.starts && row.passes < row.starts)
        comparison = 'Hold the worker fixed and compare the original instructions with one typed example or explicit acceptance criterion.';
      else if (row.comparisons)
        comparison = 'Repeat the leading comparison on a new task of this operation. Separate generation from inspection.';
      else if (row.starts >= 3)
        comparison = 'Compare Luna Low and Medium on the same input and check whether added effort changes acceptance.';
      if (row.measured < row.starts) comparison += ' Fill missing timing and token evidence on the next measured attempt.';
    }
  } catch {
    // Missing or invalid local evidence leaves the general comparison available.
  }
  return finishPlan();

  function finishPlan() {
    const checks = {
      diagnose: 'Reproduce the failure and distinguish the cause from a similar symptom.',
      validate: 'Count false approvals and false rejections against a known reference.',
      critique: 'Check each finding against the evidence and record missed defects.',
      test: 'Use one passing example and one known boundary with explicit expected results.',
      synthesize: 'Trace each conclusion to its inputs and flag unresolved disagreement.',
      transform: 'Compare before and after, including the parts that must stay unchanged.',
      generate: 'Score the result against the brief and record any unmet requirement.',
    };
    const check = checks[operation];
    if (family === 'motion') comparison = 'Compare the brief with typed helper semantics on a new trajectory.';
    if (family === 'validation') comparison = 'Compare a single-source check with a matching join at the same settings.';
    if (/\b(publish|deploy|delete|payment|irreversible)\b/i.test(text)) {
      advisory = 'Manual decision required for consequential work.';
      advisorySnapshot = {
        ...(advisorySnapshot && advisorySnapshot.policy !== undefined ? { policy: advisorySnapshot.policy } : {}),
        ...(advisorySnapshot && advisorySnapshot.through !== undefined ? { through: advisorySnapshot.through } : {}),
        holdReason: 'manual decision',
      };
    }
    const label = family + ' / ' + operation + ' / complexity ' + c + ' / difficulty ' + d
      + ' / ' + bucket.role + ' / ' + bucket.sources;
    const plan = [
      'Provisional class · ' + label + '.',
      'Evidence · ' + evidence + '.',
      boundary || 'Consider missing inputs and a case where no change is correct.',
      check,
      'Work once within existing limits. Record the method and acceptance evidence where allowed. Leave unknowns blank. No additional runs.',
    ].join('\n');
    if (pending) advisory += ' Research answers awaiting review · ' + pending + '.';
    if (livePending) advisory += ' Live submissions awaiting review · ' + livePending + '.';
    return {
      plan,
      question: 'Design one controlled ' + family + ' test. ' + comparison + ' ' + check,
      advisory,
      advisorySnapshot,
      pending,
      livePending,
      bucket,
      inferred: inferred.bucket,
      choices: horizonChoices,
    };
  }
}

async function queueLongHorizon(text, question, selection, requestId, baseDir = defaultHorizonDir()) {
  const { bucket } = longHorizonClass(text);
  const fields = {
    ...horizonSelection(bucket, selection),
    inferred_family: bucket.family,
    inferred_operation: bucket.operation,
    inferred_complexity: bucket.complexity,
    inferred_difficulty: bucket.difficulty,
    inferred_sources: bucket.sources,
  };
  if (selection !== undefined) {
    if (selection.detail === true) fields.detail = true;
    if (selection.reuse !== undefined) {
      if (typeof selection.reuse !== 'number' || !Number.isSafeInteger(selection.reuse) || selection.reuse <= 0) throw new Error('Invalid procedure');
      fields.reuse = selection.reuse;
    }
    if (selection.count === true) {
      if (fields.family !== 'validation' || fields.operation !== 'validate' || fields.sources !== 'single'
          || fields.complexity !== 2 || fields.difficulty !== 2 || fields.reuse || fields.detail
          || question.length > 100) throw new Error('Invalid short count');
      fields.workload = 'count';
      fields.acceptance = 'Return only the integer count.';
    }
  }
  return writeHorizonCase(fields, question, requestId, baseDir);
}

// Treat the webview preview as an untrusted observation. The hub recomputes the answer.
async function saveHorizonCheck(kind, values, preview, requestId, baseDir = defaultHorizonDir()) {
  if (!Array.isArray(values) || values.length > 35 || !values.every((n) => Number.isSafeInteger(n) && Math.abs(n) <= 1000000)
      || !Array.isArray(preview) || preview.length > 32 || !preview.every(Number.isSafeInteger)) {
    throw new Error('Invalid local numbers');
  }
  const labels = { operation: 'validate', complexity: 2, difficulty: 2, sources: 'single', role: 'standalone' };
  if (kind === 'remaining' && values.length === 2 && preview.length === 1) {
    const [total, excluded] = values;
    if (excluded >= 0 && excluded <= total) {
      return writeHorizonCase({
        ...labels,
        family: 'validation',
        facts: { check: 'remaining', rows: [{ total, excluded }], preview },
      }, '', requestId, baseDir);
    }
  }
  if (kind === 'tick' && values.length >= 4 && preview.length === values.length - 3) {
    const [initial, velocity, acceleration, ...times] = values;
    if (times.every((t) => t >= 0 && t <= 10000)) {
      const rows = times.map((time) => ({ rule: 'tick', initial, velocity, acceleration, time }));
      return writeHorizonCase({
        ...labels,
        family: 'motion',
        facts: { check: 'position', rows, preview },
      }, '', requestId, baseDir);
    }
  }
  throw new Error('Invalid local check');
}

// Written whole under a temporary name, then linked to its own name: never over a file that is
// there. A file already there under that name is what an earlier try of the same request wrote, so
// it is kept and named. Changed from the original, which renamed over it.
async function writeOnce(file, payload) {
  const dir = path.dirname(file);
  const tmp = file + '.' + crypto.randomBytes(6).toString('hex') + '.tmp';
  await fs.promises.mkdir(dir, { recursive: true, mode: 0o700 });
  try {
    await fs.promises.writeFile(tmp, JSON.stringify(payload), { flag: 'wx', mode: 0o600, encoding: 'utf8' });
    try {
      await fs.promises.link(tmp, file);
    } catch (error) {
      if (!error || error.code !== 'EEXIST') throw error;
    }
    return file;
  } finally {
    await fs.promises.unlink(tmp).catch(() => undefined);
  }
}

async function writeHorizonCase(fields, question, requestId, baseDir = defaultHorizonDir()) {
  const dir = path.join(baseDir, 'inbox');
  const suffix = typeof requestId === 'string' && requestId.trim()
    ? crypto.createHash('sha256').update(requestId.trim()).digest('hex').slice(0, 16)
    : crypto.randomUUID();
  const task = String(fields.family) + '-' + suffix;
  const file = path.join(dir, task + '.json');
  return writeOnce(file, { task, ...fields, question });
}

function sameBucket(a, b) {
  return a.family === b.family && a.operation === b.operation && a.complexity === b.complexity
    && a.difficulty === b.difficulty && a.role === b.role && a.sources === b.sources;
}

function advisoryOf(raw) {
  if (!raw || typeof raw !== 'object') return undefined;
  const snap = {
    ...(typeof raw.policy === 'string' && raw.policy.length <= 64 ? { policy: raw.policy } : {}),
    ...(typeof raw.through === 'number' && Number.isSafeInteger(raw.through) && raw.through >= 0 ? { through: raw.through } : {}),
    ...(typeof raw.model === 'string' && raw.model.length <= 64 ? { model: raw.model } : {}),
    ...(typeof raw.effort === 'string' && raw.effort.length <= 32 ? { effort: raw.effort } : {}),
    ...(typeof raw.holdReason === 'string' && raw.holdReason.length <= 80 ? { holdReason: raw.holdReason } : {}),
  };
  return Object.keys(snap).length ? snap : undefined;
}

/**
 * Validate opt-in Long Horizon metadata sent from the composer when the author clicked "Use test case".
 * Recomputes inferred labels and inputDigest here so raw prompt text never leaves the task and forged labels are rejected.
 */
function parseLongHorizonAttachment(raw, prompt) {
  if (!raw || typeof raw !== 'object' || typeof prompt !== 'string') return undefined;
  const marker = prompt.lastIndexOf(HORIZON_PREFIX);
  if (marker < 0 || !prompt.endsWith(HORIZON_SUFFIX)) return undefined;
  const original = prompt.slice(0, marker).trim();
  if (!original) return undefined;
  const { bucket: inferred } = longHorizonClass(original);
  let selected;
  try {
    selected = horizonSelection(inferred, raw.selected);
  } catch {
    return undefined;
  }
  const reuse = typeof raw.reuse === 'number' && Number.isSafeInteger(raw.reuse) && raw.reuse > 0 ? raw.reuse : undefined;
  const advisory = advisoryOf(raw.advisory);
  return {
    version: 1,
    inferred,
    selected,
    override: !sameBucket(inferred, selected),
    inputDigest: crypto.createHash('sha256').update(original, 'utf8').digest('hex'),
    attachedAt: new Date().toISOString(),
    ...(reuse !== undefined ? { reuse } : {}),
    ...(advisory ? { advisory } : {}),
  };
}

// The record kept on the board for one task, read back from the board's preferences. It is checked
// again each time, as anything from the page or the board is: a label outside the lists, a digest
// that is not one, or a time that is not one, and it is not taken.
function parseHorizonRecord(raw) {
  if (!raw || typeof raw !== 'object' || raw.v !== 1) return undefined;
  const meta = raw.meta;
  if (!meta || typeof meta !== 'object' || meta.version !== 1 || !meta.inferred || !meta.selected) return undefined;
  let inferred, selected;
  try {
    inferred = horizonSelection(undefined, meta.inferred);
    selected = horizonSelection(undefined, meta.selected);
  } catch {
    return undefined;
  }
  if (typeof meta.inputDigest !== 'string' || !/^[0-9a-f]{64}$/.test(meta.inputDigest)) return undefined;
  if (typeof meta.attachedAt !== 'string' || !Number.isFinite(Date.parse(meta.attachedAt))) return undefined;
  const reuse = typeof meta.reuse === 'number' && Number.isSafeInteger(meta.reuse) && meta.reuse > 0 ? meta.reuse : undefined;
  const advisory = advisoryOf(meta.advisory);
  const provider = typeof raw.provider === 'string' && /^[a-z]{1,20}$/.test(raw.provider) ? raw.provider : '';
  const parent = Number.isSafeInteger(raw.parent) && raw.parent > 0 ? raw.parent : null;
  return {
    v: 1,
    provider,
    parent,
    meta: {
      version: 1,
      inferred,
      selected,
      override: !sameBucket(inferred, selected),
      inputDigest: meta.inputDigest,
      attachedAt: new Date(Date.parse(meta.attachedAt)).toISOString(),
      ...(reuse !== undefined ? { reuse } : {}),
      ...(advisory ? { advisory } : {}),
    },
  };
}

// The project's hash, as the original computes project_hash: the first 16 hex digits of the
// SHA-256 of its resolved folder.
function projectHash(repoPath) {
  return crypto.createHash('sha256').update(path.resolve(repoPath), 'utf8').digest('hex').slice(0, 16);
}

// A task's code in a receipt, and the receipt's file name. Changed from the original, whose cards
// had ids of their own: a task here is a number, and two projects can both have a task #3.
function cardCode(repoPath, id) {
  return SOURCE + '-' + projectHash(repoPath) + '-' + id;
}

/**
 * Write an anonymized outcome receipt to <base>/outcomes/entomatica-<project hash>-<number>.json, for a
 * task with a record only, and only once: a receipt there is never written again.
 * Never exports raw prompts, titles, paths, or account emails, and never treats task completion as an independent review pass.
 * `task` is the task as the board's snapshot last showed it, or undefined for one gone before it was seen.
 */
async function writeLongHorizonOutcome(id, task, record, repoPath, resolution, baseDir = defaultHorizonDir()) {
  if (!record || !record.meta || !Number.isSafeInteger(id) || id <= 0 || !RESOLUTIONS.includes(resolution)) return undefined;
  const meta = record.meta;
  const shown = task && typeof task === 'object' ? task : {};
  const resolvedAt = new Date().toISOString();
  const created = Number.isFinite(shown.created) && shown.created > 0 ? new Date(shown.created * 1000).toISOString() : meta.attachedAt;
  const startMs = Date.parse(created);
  const endMs = Date.parse(resolvedAt);
  const elapsedSeconds = Number.isFinite(startMs) && Number.isFinite(endMs) && endMs >= startMs ? Math.round((endMs - startMs) / 1000) : null;
  const parent = Number.isSafeInteger(shown.parent) && shown.parent > 0 ? shown.parent : record.parent;
  const word = (value) => (typeof value === 'string' && value.trim() && value.length <= 200 ? value.trim() : null);
  const code = cardCode(repoPath, id);
  const payload = {
    version: 1,
    // Changed from the original: "entomatica", never "entomatical", which names the other app.
    source: SOURCE,
    // Changed: entomatica-<project hash>-<number>, since a number alone is not unique across projects.
    card_id: code,
    objective: parent ? cardCode(repoPath, parent) : code,
    input_digest: meta.inputDigest,
    project_hash: projectHash(repoPath),
    inferred: meta.inferred,
    selected: meta.selected,
    override: meta.override,
    reuse: meta.reuse ?? null,
    advisory: {
      policy: (meta.advisory && meta.advisory.policy) ?? null,
      through: (meta.advisory && meta.advisory.through) ?? null,
      model: (meta.advisory && meta.advisory.model) ?? null,
      effort: (meta.advisory && meta.advisory.effort) ?? null,
      hold_reason: (meta.advisory && meta.advisory.holdReason) ?? null,
    },
    provider: word(shown.provider) || record.provider || 'claude',
    requested_model: word(shown.model),
    // The board does not say which model served the task: written as the original does with none.
    served_model: null,
    requested_effort: word(shown.effort),
    // A strict profile is not a thing on this board.
    profile: 'provider-defaults',
    resolution,
    independent_review_required: true,
    checks_status: shown.checks === 'passed' || shown.checks === 'failed' ? shown.checks : null,
    // Not on this board: no judge, no usage runs, no measured tokens, no count of turns.
    judged: null,
    // Its session was stopped by the person (the snapshot's `stopped`).
    interrupted: shown.stopped === true,
    turns: null,
    usage_runs: 0,
    tokens_measured: null,
    created_at: created,
    resolved_at: resolvedAt,
    elapsed_seconds: elapsedSeconds,
  };
  return writeOnce(path.join(baseDir, 'outcomes', code + '.json'), payload);
}

// Whether a receipt for this task of this project is there already.
function outcomeWritten(id, repoPath, baseDir = defaultHorizonDir()) {
  return fs.existsSync(path.join(baseDir, 'outcomes', cardCode(repoPath, id) + '.json'));
}

module.exports = {
  HORIZON_PREFIX,
  HORIZON_SUFFIX,
  SOURCE,
  RESOLUTIONS,
  horizonChoices,
  defaultHorizonDir,
  horizonResumeCommand,
  longHorizonClass,
  horizonSelection,
  longHorizonPlan,
  queueLongHorizon,
  saveHorizonCheck,
  parseLongHorizonAttachment,
  parseHorizonRecord,
  projectHash,
  cardCode,
  writeLongHorizonOutcome,
  outcomeWritten,
};
