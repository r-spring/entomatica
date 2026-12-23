'use strict';
// The Long Horizon module (long-horizon.js), held to what the original's was. Every call is given a
// scratch folder of its own that stands in for ~/.longhorizen, so nothing is read or written in the
// real one. Nothing here starts a program.
//
// Adapted from the original app's test: test/long-horizon.test.js,
// r-spring/entomatical development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL
// version 3 (its LICENSE file). Changed: it loads this sidebar's plain-JavaScript module; a retried
// request finds the file it wrote and nothing is written over it; forged labels are refused; and the
// receipt is made from a task as this board shows it, with source "entomatica", the card's code
// entomatica-<project hash>-<number> (its parent's the same way), and is written once.
const { test } = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const lh = require('../long-horizon.js');

function withTempDir(fn) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'lh-test-'));
  return Promise.resolve().then(() => fn(dir)).finally(() => fs.rmSync(dir, { recursive: true, force: true }));
}

const CLASS = { family: 'validation', operation: 'validate', complexity: 2, difficulty: 2, role: 'standalone', sources: 'single' };

test('queueLongHorizon and saveHorizonCheck are idempotent by requestId', async () => {
  await withTempDir(async (dir) => {
    const f1 = await lh.queueLongHorizon('Validate a single schema', 'Does single schema reject empty?', CLASS, 'req-queue-1', dir);
    const f2 = await lh.queueLongHorizon('Validate a single schema', 'Does single schema reject empty?', CLASS, 'req-queue-1', dir);
    assert.equal(f1, f2);
    assert.equal(fs.readdirSync(path.join(dir, 'inbox')).length, 1);
    // Only the labels and the question typed: not the draft.
    const queued = JSON.parse(fs.readFileSync(f1, 'utf8'));
    assert.equal(queued.question, 'Does single schema reject empty?');
    assert.equal(JSON.stringify(queued).includes('Validate a single schema'), false);

    const c1 = await lh.saveHorizonCheck('remaining', [10, 3], [7], 'req-local-1', dir);
    const c2 = await lh.saveHorizonCheck('remaining', [10, 3], [7], 'req-local-1', dir);
    assert.equal(c1, c2);
    assert.equal(fs.readdirSync(path.join(dir, 'inbox')).length, 2);
    await assert.rejects(lh.saveHorizonCheck('remaining', [3, 10], [-7], 'req-local-2', dir));
  });
});

test('parseLongHorizonAttachment requires attached block and computes digest + override', () => {
  const original = 'Validate a single schema record';
  const prompt = original + lh.HORIZON_PREFIX + 'Provisional class' + lh.HORIZON_SUFFIX;
  assert.equal(lh.parseLongHorizonAttachment({ selected: CLASS }, original), undefined);
  assert.equal(lh.parseLongHorizonAttachment({ selected: { ...CLASS, family: 'forged' } }, prompt), undefined, 'a forged label is refused');

  const meta = lh.parseLongHorizonAttachment({
    selected: CLASS,
    reuse: 42,
    advisory: { policy: 'shadow-3', through: 1700, holdReason: 'sparse evidence' },
  }, prompt);
  assert.ok(meta);
  assert.equal(meta.version, 1);
  assert.equal(meta.override, true); // role changed from unknown -> standalone
  assert.equal(meta.inferred.role, 'unknown');
  assert.equal(meta.selected.role, 'standalone');
  assert.equal(meta.reuse, 42);
  assert.equal(meta.advisory?.policy, 'shadow-3');
  assert.equal(meta.inputDigest, crypto.createHash('sha256').update(original, 'utf8').digest('hex'));
});

test('writeLongHorizonOutcome writes only for recorded tasks, once, and strips private fields', async () => {
  await withTempDir(async (dir) => {
    const repo = 'C:/Users/sample/private-repo';
    assert.equal(await lh.writeLongHorizonOutcome(4, { id: 4, created: 1765756800 }, undefined, repo, 'finished', dir), undefined);
    assert.equal(fs.existsSync(path.join(dir, 'outcomes')), false);

    const original = 'Secret customer prompt with alice@example.com';
    const prompt = original + lh.HORIZON_PREFIX + 'Plan' + lh.HORIZON_SUFFIX;
    const meta = lh.parseLongHorizonAttachment({ selected: CLASS }, prompt);
    const record = lh.parseHorizonRecord({ v: 1, provider: 'codex', parent: 2, meta });
    assert.ok(record, 'a record read back from the board is taken');
    const task = { id: 5, title: 'Secret title', prompt, provider: 'codex', model: 'gpt-6-luna', effort: 'low', parent: 2, created: 1765756800, checks: 'passed', stopped: false };
    const file = await lh.writeLongHorizonOutcome(5, task, record, repo, 'finished', dir);
    assert.ok(file);
    const code = 'entomatica-' + lh.projectHash(repo) + '-5';
    assert.equal(path.basename(file), code + '.json');
    const raw = fs.readFileSync(file, 'utf8');
    for (const secret of ['Secret customer prompt', 'alice@example.com', 'private-repo', 'Secret title']) assert.equal(raw.includes(secret), false, secret);
    const rec = JSON.parse(raw);
    assert.equal(rec.source, 'entomatica');
    assert.equal(rec.card_id, code);
    assert.equal(rec.objective, 'entomatica-' + lh.projectHash(repo) + '-2');
    assert.equal(rec.requested_model, 'gpt-6-luna');
    assert.equal(rec.served_model, null);
    assert.equal(rec.resolution, 'finished');
    assert.equal(rec.independent_review_required, true);
    assert.equal(rec.checks_status, 'passed');
    assert.equal(rec.tokens_measured, null);
    assert.equal(rec.usage_runs, 0);
    assert.equal(rec.profile, 'provider-defaults');

    // Written once: a second end of the same task leaves the first receipt as it was.
    await lh.writeLongHorizonOutcome(5, task, record, repo, 'done', dir);
    assert.equal(fs.readFileSync(file, 'utf8'), raw);
    assert.deepEqual(fs.readdirSync(path.join(dir, 'outcomes')), [code + '.json']);
    assert.equal(lh.outcomeWritten(5, repo, dir), true);
  });
});
