'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { cliEnv, terminalClearEnv, launchGuardedTerminal } = require('../host-util.js');
const { exec, streamCommand } = require('../host/helpers.js');
const { CardTerminalSession } = require('../card-terminal.js');
const { spawnGrokOwner } = require('../grok-panel.js');

function withEnv(t, patch) {
  const prev = {};
  for (const [k, v] of Object.entries(patch)) {
    prev[k] = Object.hasOwn(process.env, k) ? process.env[k] : undefined;
    if (v === undefined) delete process.env[k];
    else process.env[k] = v;
  }
  t.after(() => {
    for (const [k, v] of Object.entries(prev)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  });
}

function fakeChild() {
  const child = new EventEmitter();
  child.stdout = new EventEmitter();
  child.stderr = new EventEmitter();
  child.stdin = Object.assign(new EventEmitter(), { write: () => true, end: () => {} });
  child.kill = () => {};
  return child;
}

test('cliEnv strips session-identity vars case-insensitively and preserves other vars without mutating input', () => {
  const base = {
    ENTOMATICA_TASK: '42',
    entomatica_task: '99',
    ENTOMATICA_ATTEMPT: '3',
    Entomatica_Attempt: '4',
    ENTOMATICA_PROJECT: '/tmp/other',
    entomatica_PROJECT: '/tmp/other2',
    ENTOMATICA_HOME: '/tmp/ento-home',
    ENTOMATICA_HORIZON_DIR: '/tmp/horizon',
    PATH: '/usr/bin',
  };
  const snapshot = { ...base };
  const out = cliEnv(base);
  assert.deepEqual(base, snapshot);
  assert.deepEqual(out, {
    ENTOMATICA_HOME: '/tmp/ento-home',
    ENTOMATICA_HORIZON_DIR: '/tmp/horizon',
    PATH: '/usr/bin',
  });
});

test('terminalClearEnv nulls session-identity vars and any mixed-case variants without mutating input', () => {
  const base = {
    entomatica_task: '7',
    Entomatica_Project: '/tmp/other',
    ENTOMATICA_HOME: '/tmp/ento-home',
  };
  const snapshot = { ...base };
  const out = terminalClearEnv(base);
  assert.deepEqual(base, snapshot);
  assert.deepEqual(out, {
    ENTOMATICA_TASK: null,
    ENTOMATICA_ATTEMPT: null,
    ENTOMATICA_PROJECT: null,
    entomatica_task: null,
    Entomatica_Project: null,
  });
});

test('exec and streamCommand spawn real subprocesses without session-identity vars while preserving ENTOMATICA_HOME', async (t) => {
  withEnv(t, {
    ENTOMATICA_TASK: '42',
    ENTOMATICA_ATTEMPT: '3',
    ENTOMATICA_PROJECT: '/tmp/other',
    ENTOMATICA_HOME: '/tmp/ento-home',
  });
  const script = "console.log(JSON.stringify({ task: process.env.ENTOMATICA_TASK, attempt: process.env.ENTOMATICA_ATTEMPT, project: process.env.ENTOMATICA_PROJECT, home: process.env.ENTOMATICA_HOME }))";

  const execRes = await exec(process.execPath, ['-e', script]);
  assert.equal(execRes.ok, true, execRes.error);
  assert.deepEqual(JSON.parse(execRes.stdout.trim()), { home: '/tmp/ento-home' });

  const lines = [];
  const streamRes = await streamCommand(process.execPath, ['-e', script], process.cwd(), (stream, line) => {
    if (stream === 'stdout') lines.push(line);
  });
  assert.equal(streamRes.ok, true, streamRes.error);
  assert.deepEqual(JSON.parse(lines.join('')), { home: '/tmp/ento-home' });

  assert.equal(process.env.ENTOMATICA_TASK, '42');
  assert.equal(process.env.ENTOMATICA_ATTEMPT, '3');
  assert.equal(process.env.ENTOMATICA_PROJECT, '/tmp/other');
  assert.equal(process.env.ENTOMATICA_HOME, '/tmp/ento-home');
});

test('CardTerminalSession.start, spawnGrokOwner, and launchGuardedTerminal scrub session-identity vars', (t) => {
  withEnv(t, {
    ENTOMATICA_TASK: '42',
    ENTOMATICA_ATTEMPT: '3',
    ENTOMATICA_PROJECT: '/tmp/other',
    ENTOMATICA_HOME: '/tmp/ento-home',
  });

  let cardOpts;
  const session = new CardTerminalSession({
    cli: 'entomatica',
    root: '/tmp/board',
    id: 4,
    spawn: (_cli, _args, opts) => { cardOpts = opts; return fakeChild(); },
  });
  session.start();
  assert.equal(cardOpts.env.ENTOMATICA_TASK, undefined);
  assert.equal(cardOpts.env.ENTOMATICA_ATTEMPT, undefined);
  assert.equal(cardOpts.env.ENTOMATICA_PROJECT, undefined);
  assert.equal(cardOpts.env.ENTOMATICA_HOME, '/tmp/ento-home');

  let grokOpts;
  spawnGrokOwner(
    { spawn: (_cli, _args, opts) => { grokOpts = opts; return fakeChild(); } },
    'entomatica',
    '/tmp/board',
    4,
    1234,
  );
  assert.equal(grokOpts.env.ENTOMATICA_TASK, undefined);
  assert.equal(grokOpts.env.ENTOMATICA_ATTEMPT, undefined);
  assert.equal(grokOpts.env.ENTOMATICA_PROJECT, undefined);
  assert.equal(grokOpts.env.ENTOMATICA_HOME, '/tmp/ento-home');

  let termOpts;
  let shown = false;
  const fakeVscode = {
    window: {
      createTerminal: (opts) => {
        termOpts = opts;
        return { show: () => { shown = true; } };
      },
    },
  };
  launchGuardedTerminal(fakeVscode, 'Test', 'entomatica', ['measure', 'start'], '/tmp/board', { warn: (m) => { throw new Error(m); } });
  assert.equal(shown, true);
  assert.equal(termOpts.env.ENTOMATICA_TASK, null);
  assert.equal(termOpts.env.ENTOMATICA_ATTEMPT, null);
  assert.equal(termOpts.env.ENTOMATICA_PROJECT, null);

  assert.equal(process.env.ENTOMATICA_TASK, '42');
  assert.equal(process.env.ENTOMATICA_ATTEMPT, '3');
  assert.equal(process.env.ENTOMATICA_PROJECT, '/tmp/other');
  assert.equal(process.env.ENTOMATICA_HOME, '/tmp/ento-home');
});
