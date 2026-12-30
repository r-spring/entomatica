'use strict';
// Antigravity's own panel (antigravity.js) against a fake window: the extension's exports, its
// server and the clock are stand-ins below, so no server is called, no extension is activated, no
// webview is opened and no provider's program is started.
// Carried over from the cases of test/provider-panel.test.js (Entomatical,
// r-spring/entomatical, branch development/entomatica, at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file) that still apply to a task's own tab, written again for
// this module; the case for begin sending no message is new.
const test = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const agy = require('../antigravity.js');

const REPO = 'c:\\work\\Repo';
const WORKTREE = 'c:\\work\\Repo\\.entomatica\\wt\\a1b2c3';
const WT_FOLDER = 'c:/work/repo/.entomatica/wt/a1b2c3';
const iso = (ms) => new Date(ms).toISOString();
const summary = (folder, { running = false, created = Date.UTC(2026, 11, 1), reason, meta = {} } = {}) => ({
  status: running ? 'CASCADE_RUN_STATUS_RUNNING' : 'CASCADE_RUN_STATUS_IDLE', createdTime: iso(created), lastUserInputTime: iso(created),
  workspaces: [{ workspaceFolderAbsoluteUri: `file:///${folder}` }], trajectoryMetadata: { workspaceUris: [`file:///${folder.replace(':', '%3A')}`], ...meta },
  ...(reason ? { latestExecutorTerminationReason: reason } : {}),
});
const MODELS = [
  { modelId: 'gemini-4-neon-high', modelOrAlias: { model: 'NEON_HIGH' } },
  { modelId: 'gemini-4-neon-low', modelOrAlias: { model: 'NEON_LOW' } },
  { modelId: 'gemini-4-carbon-high', modelOrAlias: { model: 'CARBON_HIGH' } },
  { modelId: 'gemini-3-carbon-high', modelOrAlias: { model: 'OLD_CARBON' } },
  { modelId: 'plain-model', modelOrAlias: { model: 'PLAIN' } },
];

// A fake window. `routes` answers a server method by name: a value is sent as JSON with 200, a
// function is called with the request body and may answer { status, body } or throw.
function fakeHost(routes = {}, { api = { port: 4100, csrfToken: 'tok' }, installed = true, platform = 'win32' } = {}) {
  const posts = [], sleeps = [], activations = [];
  const host = {
    platform, installed: () => installed,
    activate: async (id) => { activations.push(id); return typeof api === 'function' ? api() : api; },
    exportsIfActive: () => (typeof api === 'function' ? api() : api),
    fileUri: (file) => `file:///${file.replace(/\\/g, '/').replace(':', '%3A')}`,
    sleep: async (ms) => { sleeps.push(ms); },
    post: async (url, headers, body, timeoutMs) => {
      const op = url.split('/').pop(), request = JSON.parse(body);
      posts.push({ url, op, headers, request, timeoutMs });
      const route = routes[op];
      if (route === undefined) throw new Error(`no route for ${op}`);
      const answer = typeof route === 'function' ? await route(request, posts.length) : route;
      return answer && typeof answer.status === 'number' ? answer : { status: 200, body: JSON.stringify(answer) };
    },
  };
  return { host, posts, sleeps, activations };
}
const ops = (posts) => posts.map((p) => p.op);

test('the server list is mapped as the original maps it, and Stop cancels running descendants first', async () => {
  assert.deepEqual([agy.normalFolder(WORKTREE, 'win32'), agy.normalFolder('file:///c%3A/Work/Repo/.entomatica/wt/a1b2c3/', 'win32'),
    agy.normalFolder('file:///home/dev/My%20Repo/wt/a1', 'linux')], [WT_FOLDER, WT_FOLDER, '/home/dev/My Repo/wt/a1']);

  const all = agy.conversationsFrom({ trajectorySummaries: {
    idle: summary('c:/w/a'), busy: summary('c:/w/a', { running: true }),
    stopped: summary('c:/w/b', { reason: 'EXECUTOR_TERMINATION_REASON_USER_CANCELED' }),
    failed: summary('c:/w/b', { reason: 'EXECUTOR_TERMINATION_REASON_ERROR' }),
    asking: { ...summary('c:/w/b'), waitingSteps: [{}] },
    killed: { ...summary('c:/w/b', { running: true }), killed: true },
    renamed: { ...summary('c:/w/c'), status: 'CASCADE_RUN_STATUS_SOMETHING_NEW' }, junk: 7,
  } }, 'win32');
  assert.deepEqual([...all.keys()], ['idle', 'busy', 'stopped', 'failed', 'asking', 'killed', 'renamed']);
  assert.deepEqual(all.get('idle'), { running: false, waiting: false, killed: false, cancelled: false, failed: false, folders: ['c:/w/a'], project: undefined, created: Date.UTC(2026, 11, 1), lastInput: Date.UTC(2026, 11, 1) });
  assert.deepEqual(['busy', 'stopped', 'failed', 'asking', 'killed', 'renamed'].map((k) => { const e = all.get(k); return [e.running, e.waiting, e.killed, e.cancelled, e.failed]; }),
    [[true, false, false, false, false], [false, false, false, true, false], [false, false, false, false, true], [true, true, false, false, false], [false, false, true, false, false], [false, false, false, false, false]]);
  assert.deepEqual([agy.conversationsFrom({}).size, agy.conversationsFrom('no').size], [0, 0]);

  // Its title is the one the person gave it, else the one Antigravity made, else none.
  const titled = agy.conversationsFrom({ trajectorySummaries: {
    made: { ...summary('c:/w/a'), summary: ' Fix the\nfooter ' }, given: { ...summary('c:/w/a'), summary: 'Fix the footer', annotations: { title: 'Footer' } },
    blank: { ...summary('c:/w/a'), summary: ' ', annotations: { archived: true } },
  } }, 'win32');
  assert.deepEqual(['made', 'given', 'blank'].map((k) => titled.get(k).title), ['Fix the footer', 'Footer', undefined]);
  assert.deepEqual(['made', 'given', 'blank'].map((k) => titled.get(k).archived), [undefined, undefined, true]);

  const family = agy.conversationsFrom({ trajectorySummaries: {
    coord: summary('c:/w/a'), worker: summary('c:/w/a', { running: true, meta: { parentConversationId: 'coord', rootConversationId: 'coord' } }),
    idleCoord: summary('c:/w/b'), killedWorker: { ...summary('c:/w/b', { running: true, meta: { parentConversationId: 'idleCoord', rootConversationId: 'idleCoord' } }), killed: true },
    deepRoot: summary('c:/w/c'), mid: summary('c:/w/c', { meta: { parentConversationId: 'deepRoot' } }), leaf: summary('c:/w/c', { running: true, meta: { parentConversationId: 'mid' } }),
    askRoot: summary('c:/w/d'), askChild: { ...summary('c:/w/d', { meta: { rootConversationId: 'askRoot' } }), waitingSteps: [{}] },
    flags: { ...summary('c:/w/e'), notFullyIdle: true }, children: { ...summary('c:/w/e'), hasActiveChildren: true },
    subagents: { ...summary('c:/w/e'), hasRunningSubagents: true }, background: { ...summary('c:/w/e'), backgroundTaskCount: 2 },
  } }, 'win32');
  assert.deepEqual(['coord', 'idleCoord', 'deepRoot', 'mid', 'askRoot', 'flags', 'children', 'subagents', 'background'].map((k) => family.get(k).running),
    [true, false, true, true, true, true, true, true, true]);
  assert.deepEqual([family.get('askRoot').waiting, family.get('worker').parent, family.get('worker').root, family.get('mid').root], [true, 'coord', 'coord', undefined]);

  const f = fakeHost({
    GetAllCascadeTrajectories: { trajectorySummaries: {
      coord: summary('c:/w/a'), worker: summary('c:/w/a', { running: true, meta: { parentConversationId: 'coord', rootConversationId: 'coord' } }),
      grandchild: summary('c:/w/a', { running: true, meta: { parentConversationId: 'worker' } }),
      idleWorker: summary('c:/w/a', { meta: { parentConversationId: 'coord' } }), unrelated: summary('c:/w/z', { running: true }),
    } },
    CancelCascadeInvocation: (req) => (req.cascadeId === 'worker' ? { status: 500, body: '' } : {}),
  });
  await agy.create(f.host).stop('coord');
  assert.deepEqual(f.posts.filter((p) => p.op === 'CancelCascadeInvocation').map((p) => p.request.cascadeId), ['worker', 'grandchild', 'coord']);
});

test('begin finds or makes the project, checks the conversation and sends no message', async () => {
  for (const scenario of ['existing', 'workspace-only too', 'several', 'new', 'wrong project', 'wrong worktree']) {
    let projectId;
    const repoUri = `file:///${REPO.replace(/\\/g, '/').replace(':', '%3A')}`, uri = `file:///${WORKTREE.replace(/\\/g, '/').replace(':', '%3A')}`;
    const projects = {
      existing: [{ id: 'other', projectResources: { resources: [{ folderUri: uri }] } }, { id: 'root', projectResources: { resources: [{ gitFolder: { folderUri: repoUri } }] } }],
      'workspace-only too': [{ id: 'auto', isWorkspaceOnly: true, projectResources: { resources: [{ folderUri: repoUri }] } }, { id: 'root', projectResources: { resources: [{ folderUri: 'file:///C:/Work/Repo/' }] } }, { id: 'gone', archived: true, projectResources: { resources: [{ folderUri: repoUri }] } }],
      several: [{ id: 'one', projectResources: { resources: [{ folderUri: repoUri }] } }, { id: 'two', projectResources: { resources: [{ folderUri: repoUri }] } }],
    }[scenario.startsWith('wrong') ? 'existing' : scenario] || [{ id: 'other', projectResources: { resources: [{ folderUri: uri }] } }];
    const all = {};
    const f = fakeHost({
      GetCascadeModelConfigData: { clientModelConfigs: MODELS },
      ListProjects: { projectIds: projects.map((p) => p.id) },
      ReadProjects: { projects },
      CreateProject: (req) => { assert.equal(scenario, 'new'); assert.deepEqual([req.project.name, req.project.isWorkspaceOnly, req.project.projectResources.resources], ['Repo', true, [{ folderUri: repoUri }]]); projectId = req.project.id; return {}; },
      StartCascade: (req) => {
        if (scenario !== 'new') projectId = 'root';
        assert.deepEqual(req, { source: 'CORTEX_TRAJECTORY_SOURCE_VSCODE', requestedModel: 'CARBON_HIGH', projectEnvConfig: { projectId }, workspaceUris: [uri], overrideWorkspaceUris: [uri] });
        all.fresh = summary(scenario === 'wrong worktree' ? 'c:/work/another' : WT_FOLDER, { meta: { projectId: scenario === 'wrong project' ? 'elsewhere' : projectId } });
        return { cascadeId: 'fresh' };
      },
      GetAllCascadeTrajectories: () => ({ trajectorySummaries: all }),
    });
    const begun = agy.create(f.host).begin({ folder: WORKTREE, repository: REPO, model: 'carbon' });
    if (scenario === 'several') { await assert.rejects(begun, /Several Antigravity projects include c:\\work\\Repo\. The board cannot choose between them\./); continue; }
    if (scenario.startsWith('wrong')) { await assert.rejects(begun, /did not open the conversation in the selected project and task worktree/); continue; }
    assert.deepEqual(await begun, { conversation: 'fresh', model: 'CARBON_HIGH', project: projectId }, scenario);
    assert.deepEqual(ops(f.posts), ['GetCascadeModelConfigData', 'ListProjects', 'ReadProjects', ...(scenario === 'new' ? ['CreateProject'] : []), 'StartCascade', 'GetAllCascadeTrajectories'], scenario);
    assert.ok(!f.posts.some((p) => p.op === 'SendUserCascadeMessage'), 'begin sends no message');
    assert.deepEqual(f.posts[0].headers, { 'Content-Type': 'application/json', 'Connect-Protocol-Version': '1', 'x-codeium-csrf-token': 'tok' });
    assert.equal(f.posts[0].url, 'http://127.0.0.1:4100/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData');
    assert.equal(f.posts[0].timeoutMs, 5000);
  }
});

test('a 409 to CreateProject looks again, then adds the folder hash to the name', async () => {
  const repo = 'c:\\work2\\repo', repoUri = 'file:///c%3A/work2/repo', folder = 'c:/work2/repo/.entomatica/wt/a1b2c3', wt = 'c:\\work2\\repo\\.entomatica\\wt\\a1b2c3';
  for (const scenario of ['unique name', 'own project appeared', 'still 409']) {
    const created = [], all = {};
    let lists = 0, projectId;
    const f = fakeHost({
      GetCascadeModelConfigData: { clientModelConfigs: MODELS },
      ListProjects: () => { lists++; return { projectIds: ['old'] }; },
      ReadProjects: () => ({ projects: [{ id: 'old', projectResources: { resources: [{ folderUri: 'file:///c%3A/work1/repo' }] } },
        ...(scenario === 'own project appeared' && created.length ? [{ id: 'mine', projectResources: { resources: [{ folderUri: repoUri }] } }] : [])] }),
      CreateProject: (req) => {
        created.push(req.project.name);
        if (req.project.name === 'repo' || scenario === 'still 409') return { status: 409, body: '{}' };
        projectId = req.project.id; return {};
      },
      StartCascade: (req) => {
        if (scenario === 'own project appeared') projectId = 'mine';
        assert.equal(req.projectEnvConfig.projectId, projectId);
        all.fresh = summary(folder, { meta: { projectId } });
        return { cascadeId: 'fresh' };
      },
      GetAllCascadeTrajectories: () => ({ trajectorySummaries: all }),
    });
    const begun = agy.create(f.host).begin({ folder: wt, repository: repo });
    if (scenario === 'still 409') { await assert.rejects(begun, /Antigravity's server answered 409 to CreateProject\./); assert.equal(created.length, 2); continue; }
    assert.deepEqual([(await begun).conversation, lists], ['fresh', 2]);
    if (scenario === 'own project appeared') assert.deepEqual(created, ['repo']);
    else { assert.equal(created.length, 2); assert.match(created[1], /^repo [0-9a-f]{8}$/); }
  }
});

test('the model list is waited for, a missing model is refused, and effort is a suffix of the id', async () => {
  let asked = 0;
  const f = fakeHost({ GetCascadeModelConfigData: () => (++asked < 3 ? {} : { clientModelConfigs: MODELS }) });
  const panel = agy.create(f.host);
  assert.deepEqual([await panel.resolve('carbon'), asked], ['CARBON_HIGH', 3]);
  assert.deepEqual(f.sleeps, [500, 500]);
  assert.equal(await panel.resolve('neon', 'low'), 'NEON_LOW');
  assert.equal(await panel.resolve('gemini-4-neon', 'low'), 'NEON_LOW');
  assert.equal(await panel.resolve('gemini-4-neon'), 'NEON_HIGH');
  assert.equal(await panel.resolve('gemini-4-carbon-high'), 'CARBON_HIGH');
  assert.equal(await panel.resolve('plain-model'), 'PLAIN');
  await assert.rejects(panel.resolve('plain-model', 'low'), /^Error: The Antigravity panel does not offer plain-model at low effort\.$/);
  await assert.rejects(panel.resolve('gemini-4-carbon', 'xhigh'), /does not offer gemini-4-carbon at xhigh effort/);
  await assert.rejects(panel.resolve('missing'), /^Error: The Antigravity panel does not offer missing\.$/);
  assert.deepEqual(await panel.models(), MODELS.map((m) => ({ id: m.modelId, model: m.modelOrAlias.model })));

  const empty = fakeHost({ GetCascadeModelConfigData: {} });
  await assert.rejects(agy.create(empty.host).resolve('carbon'), /does not offer carbon/);
  assert.equal(empty.posts.length, 21);
});

test('send carries the planner settings, and an Orchestrator with settings gets its executor and the plan-and-execute mark', async () => {
  const configs = [...MODELS,
    { modelId: 'gemini-pro-orchestrator', modelOrAlias: { model: 'ORCH' } },
    { modelId: 'gemini-4-hydrogen-high', modelOrAlias: { model: 'HYDROGEN_HIGH' } },
    { modelId: 'gemini-4-hydrogen-low', modelOrAlias: { model: 'HYDROGEN_LOW' } },
    { modelId: 'gemini-4-carbon-low', modelOrAlias: { model: 'CARBON_LOW' } }];
  const all = {};
  const f = fakeHost({
    GetCascadeModelConfigData: { clientModelConfigs: configs }, SendUserCascadeMessage: {}, UpdateConversationAnnotations: {},
    ListProjects: { projectIds: ['root'] }, ReadProjects: { projects: [{ id: 'root', projectResources: { resources: [{ folderUri: 'file:///c%3A/work/Repo' }] } }] },
    StartCascade: () => { all.c1 = summary(WT_FOLDER, { meta: { projectId: 'root' } }); return { cascadeId: 'c1' }; },
    GetAllCascadeTrajectories: () => ({ trajectorySummaries: all }),
  });
  const panel = agy.create(f.host);
  await panel.send('c1', 'Do the task.', { model: 'carbon' });
  await panel.send('c1', 'And then this.');
  const sent = f.posts.filter((p) => p.op === 'SendUserCascadeMessage').map((p) => p.request);
  assert.deepEqual(sent, [
    { cascadeId: 'c1', items: [{ text: 'Do the task.' }], cascadeConfig: { plannerConfig: { planModel: 'CARBON_HIGH' } } },
    { cascadeId: 'c1', items: [{ text: 'And then this.' }], cascadeConfig: { plannerConfig: { planModel: 'NEON_HIGH' } } },
  ]);

  f.posts.length = 0;
  const orchestrator = { executorEffort: 'low' };
  assert.deepEqual(await panel.begin({ folder: WORKTREE, repository: REPO, model: 'gemini-pro-orchestrator', orchestrator }), { conversation: 'c1', model: 'ORCH', project: 'root' });
  assert.deepEqual(f.posts.filter((p) => p.op === 'UpdateConversationAnnotations').map((p) => p.request), [{ cascadeId: 'c1', annotations: { planExecute: true }, mergeAnnotations: true }]);
  await panel.send('c1', 'Plan it.', { model: 'gemini-pro-orchestrator', orchestrator });
  assert.deepEqual(f.posts.at(-1).request.cascadeConfig, { plannerConfig: { planModel: 'CARBON_HIGH', planExecuteConfig: { executionModel: 'HYDROGEN_LOW' } } });

  f.posts.length = 0;
  await panel.begin({ folder: WORKTREE, repository: REPO, model: 'gemini-pro-orchestrator' });
  assert.ok(!f.posts.some((p) => p.op === 'UpdateConversationAnnotations' || p.op === 'SendUserCascadeMessage'));
  await assert.rejects(panel.send('c1', 'x', { model: 'gemini-pro-orchestrator', orchestrator: { executor: 'nope' } }), /Unknown Orchestrator executor nope\./);
  await assert.rejects(panel.send('c1', 'x', { model: 'gemini-4-neon', orchestrator }), /apply only to Antigravity Orchestrator models/);
});

test('a message still waiting for the model list when its conversation is stopped is never sent', async () => {
  let answerModels;
  const f = fakeHost({
    GetCascadeModelConfigData: () => new Promise((resolve) => { answerModels = () => resolve({ clientModelConfigs: MODELS }); }),
    GetAllCascadeTrajectories: { trajectorySummaries: {} }, CancelCascadeInvocation: {}, SendUserCascadeMessage: {},
  });
  const panel = agy.create(f.host);
  const waiting = () => new Promise((resolve) => setImmediate(resolve));

  const sending = panel.send('c1', 'Do the task.', { model: 'carbon' });
  const refused = assert.rejects(sending, /stopped before its message was sent/);
  await waiting();
  await panel.stop('c1');
  answerModels();
  await refused;
  assert.ok(!f.posts.some((p) => p.op === 'SendUserCascadeMessage'), 'no turn starts after Stop');

  // Stop is about that message only: the next one goes out, and so does another conversation's.
  for (const [id, stopped] of [['c1', undefined], ['c2', 'c1']]) {
    const next = panel.send(id, 'Go on.', { model: 'carbon' });
    await waiting();
    if (stopped) await panel.stop(stopped);
    answerModels();
    await next;
    assert.equal(f.posts.at(-1).op, 'SendUserCascadeMessage');
    assert.equal(f.posts.at(-1).request.cascadeId, id);
  }
});

test('a refused connection is tried again, and a missing server or a bad answer says so', async () => {
  let posts = 0;
  const f = fakeHost();
  f.host.post = async () => { if (++posts === 1) throw Object.assign(new Error('connect ECONNREFUSED'), { code: 'ECONNREFUSED' }); return { status: 200, body: JSON.stringify({ trajectorySummaries: {} }) }; };
  assert.deepEqual([(await agy.create(f.host).conversations()).size, posts], [0, 2]);
  assert.deepEqual([f.sleeps, f.activations], [[500], []], 'the passive list never activates the extension');

  let tries = 0;
  const twice = fakeHost();
  twice.host.post = async () => { tries++; throw Object.assign(new Error('connect ECONNREFUSED'), { code: 'ECONNREFUSED' }); };
  await assert.rejects(agy.create(twice.host).conversations(), /ECONNREFUSED/);
  assert.equal(tries, 2);

  await assert.rejects(agy.create(fakeHost({ GetAllCascadeTrajectories: { status: 501, body: '' } }).host).conversations(), /^Error: Antigravity's server answered 501 to GetAllCascadeTrajectories\.$/);
  await assert.rejects(agy.create(fakeHost({ GetAllCascadeTrajectories: { status: 200, body: '<html>' } }).host).conversations(), /answered GetAllCascadeTrajectories with text that is not JSON/);
  await assert.rejects(agy.create(fakeHost({}, { api: { csrfToken: 'tok' } }).host).conversations(), /^Error: The Antigravity extension named no local server to ask \(it may still be starting\)\.$/);
  await assert.rejects(agy.create(fakeHost({}, { api: null }).host).stop('c1'), /named no local server/);

  const slow = fakeHost({}, { api: null });
  assert.deepEqual(await agy.create(slow.host).available(), { ok: false, error: agy.NO_SERVER });
  assert.equal(slow.sleeps.length, 20);
  assert.deepEqual(await agy.create(fakeHost({}, { installed: false }).host).available(), { ok: false, error: agy.NOT_INSTALLED });
  assert.deepEqual(await agy.create(fakeHost().host).available(), { ok: true, origin: 'http://127.0.0.1:4100' });

  const archived = fakeHost({ UpdateConversationAnnotations: {} });
  await agy.create(archived.host).archive('c1');
  await agy.create(archived.host).unarchive('c1');
  assert.deepEqual(archived.posts.map((p) => p.request), [
    { cascadeId: 'c1', annotations: { archived: true }, mergeAnnotations: true },
    { cascadeId: 'c1', annotations: { archived: false }, mergeAnnotations: true },
  ]);
});

test("the task's tab: its address, policy, sandbox and state, the links the bridge lets through, and a mint that fails", async () => {
  const url = agy.tabUrl(4100, 'conv/1', { bootstrapToken: 'tok+1', workspaceUri: 'file:///c%3A/repo', theme: 'light', platform: 'web' });
  assert.equal(url, 'http://127.0.0.1:4100/c/conv%2F1?extensionView=true&extensionVariant=vs-code&useWebSocket=true&hostTheme=light&enableMicrophone=false&platform=web&workspaceUri=file%3A%2F%2F%2Fc%253A%2Frepo#t=tok%2B1');

  const mints = [];
  let mintAnswer = { status: 200, body: JSON.stringify({ bootstrapToken: 'bt-1' }) };
  const f = fakeHost({ mint: (req) => { mints.push(req); return mintAnswer; } });
  const panel = agy.create(f.host);
  const shown = await panel.tab('conv/1', { folder: 'c:\\</script>' });
  assert.deepEqual([shown.viewType, shown.title, shown.options, shown.origin, shown.state],
    ['entomatica.antigravityTab', 'Antigravity', { enableScripts: true, retainContextWhenHidden: true, localResourceRoots: [] }, 'http://127.0.0.1:4100', { conversation: 'conv/1', folder: 'c:\\</script>' }]);
  assert.equal(shown.url, 'http://127.0.0.1:4100/c/conv%2F1?extensionView=true&extensionVariant=vs-code&useWebSocket=true&hostTheme=dark&enableMicrophone=false&platform=electron&workspaceUri=file%3A%2F%2F%2Fc%253A%2F%3C%2Fscript%3E#t=bt-1');
  assert.deepEqual([f.posts[0].url, f.posts[0].headers, mints[0]], ['http://127.0.0.1:4100/auth/mint', { 'Content-Type': 'application/json', 'x-codeium-csrf-token': 'tok' }, { allowedOrigin: 'http://127.0.0.1:4100' }]);
  assert.match(shown.html, /content="default-src 'none'; frame-src http:\/\/127\.0\.0\.1:4100 http:\/\/127\.0\.0\.1:4100\/; style-src 'nonce-[^']+'; script-src 'nonce-[^']+';"/);
  assert.match(shown.html, /sandbox="allow-scripts allow-same-origin allow-popups allow-forms allow-popups-to-escape-sandbox allow-downloads"/);
  assert.match(shown.html, /src="http:\/\/127\.0\.0\.1:4100\/c\/conv%2F1\?extensionView=true&amp;extensionVariant=vs-code&amp;useWebSocket=true&amp;hostTheme=dark/);
  assert.equal((shown.html.match(/<iframe /g) || []).length, 1);
  assert.ok(shown.html.includes('agy-ext-extension-api') && shown.html.includes('/OpenArtifact') && shown.html.includes("source:'antigravity-extension'"));
  assert.ok(!shown.html.includes('c:\\\\</script>') && shown.html.includes('c:\\\\\\u003c/script>'));
  assert.ok(!shown.html.includes('tok"') && !shown.html.includes('csrf'), 'the webview never holds the csrf token');
  assert.equal((await panel.tab('c2', { dark: false })).url.includes('hostTheme=light'), true);

  assert.deepEqual([agy.savedState(shown.state), agy.savedState({ title: 'x' }), agy.savedState(null), agy.savedState({ conversation: 'c', title: 'Saved by an older board', folder: 3 })],
    [shown.state, undefined, undefined, { conversation: 'c' }]);

  for (const answer of [{ status: 404, body: '' }, { status: 200, body: '{}' }, { status: 200, body: 'not json' }]) {
    mintAnswer = answer;
    await assert.rejects(panel.tab('c3'), (e) => e.message === agy.NO_TOKEN);
  }
  mintAnswer = () => { throw Object.assign(new Error('connect ECONNREFUSED'), { code: 'ECONNREFUSED' }); };
  f.host.post = async () => mintAnswer();
  await assert.rejects(panel.tab('c3'), (e) => e.message === agy.NO_TOKEN);
  await assert.rejects(agy.create(fakeHost({}, { api: null }).host).tab('c3'), /named no local server/);

  const b = (msg) => panel.bridge(msg);
  assert.deepEqual([
    b({ type: 'openUrl', url: 'https://example.com/a' }),
    b({ type: 'openUrl', url: 'mailto:someone@example.com' }),
    b({ type: 'openUrl', url: 'vscode://file/C:/repo/a.ts:12' }),
    b({ type: 'openUrl', url: 'file:///C:/repo/a.ts#L42' }),
    b({ type: 'openUrl', url: 'javascript:alert(1)' }),
    b({ type: 'openUrl', url: 'not a url' }),
    b({ type: 'openFile', fileUri: 'file:///C:/repo/b.ts', line: 7 }),
    b({ type: 'openFile', fileUri: 'C:\\repo\\c.ts' }),
    b({ type: 'openFile', fileUri: 'repo\\relative.ts' }),
    b({ type: 'openFile', fileUri: 'command:example' }),
    b({ type: 'openArtifact', fileUri: 'https://example.com' }),
    b({ type: 'openArtifact', fileUri: 'file:///C:/repo/plan.md#L3' }),
    b({ type: 'other' }), b(null),
  ], [
    { open: 'external', url: 'https://example.com/a' },
    { open: 'external', url: 'mailto:someone@example.com' },
    undefined,
    { open: 'file', file: 'file:///C:/repo/a.ts', line: 42 },
    undefined, undefined,
    { open: 'file', file: 'file:///C:/repo/b.ts', line: 7 },
    { open: 'file', file: 'C:\\repo\\c.ts' },
    undefined, undefined, undefined,
    { open: 'file', file: 'file:///C:/repo/plan.md', line: 3 },
    undefined, undefined,
  ]);
  assert.deepEqual(agy.bridge({ type: 'openFile', fileUri: '/home/dev/a.ts' }, 'linux'), { open: 'file', file: '/home/dev/a.ts' });
});

test('asked for the keyboard, the tab passes it on to Antigravity\u2019s message box, in a new tab once that is there and the person still is', () => {
  const origin = 'http://127.0.0.1:4100', page = 'vscode-webview://tab';
  const script = agy.tabHtml(`${origin}/c/conv1`, origin, { conversation: 'conv1' }).match(/<script nonce="[^"]+">([\s\S]*)<\/script>/)[1];
  const box = { type: 'postmessage-rpc', channel: 'agy-ext-antigravity-api', source: 'antigravity-extension', requestId: 'focus', rpcPath: '/gemini_coder.agent_ui_toolkit.iframe.AntigravityApi/SendCommand', payload: { commandId: 'focusInput' } };
  const open = (hasFocus = true) => {
    const did = [];
    let hear;
    const frame = { postMessage: (message, to) => void (message.channel === box.channel && did.push([JSON.parse(JSON.stringify(message)), to])) };
    vm.runInNewContext(script, {
      window: { origin: page, addEventListener: (type, heard) => { hear = heard; } },
      document: { getElementById: () => ({ contentWindow: frame, focus: () => did.push('frame') }), hasFocus: () => hasFocus },
      setTimeout: (again) => again(),
    });
    const ready = { type: 'postmessage-rpc', channel: 'agy-ext-extension-api', source: 'antigravity-iframe', requestId: 1, rpcPath: '/gemini_coder.agent_ui_toolkit.iframe.ExtensionApi/OnAntigravityReady', payload: {} };
    return {
      ask: (from = page) => hear({ data: { type: 'agyFocus' }, origin: from, source: {} }),
      load: () => hear({ data: ready, origin, source: frame }),
      did: () => did.splice(0),
    };
  };
  const given = ['frame', [box, origin], 'frame', [box, origin]]; // asked twice, as Google's extension does

  const shown = open();
  shown.load();
  assert.deepEqual(shown.did(), [], 'a tab that was not asked leaves the keyboard alone');
  shown.ask();
  assert.deepEqual(shown.did(), given);
  shown.ask('https://example.com');
  assert.deepEqual(shown.did(), [], 'only the editor asks');

  const fresh = open();
  fresh.ask();
  assert.deepEqual(fresh.did(), ['frame'], 'its page has the keyboard meanwhile');
  fresh.load();
  assert.deepEqual(fresh.did(), given);

  const left = open(false);
  left.ask();
  left.did();
  left.load();
  assert.deepEqual(left.did(), []);
});

test('dedicated tab storage persists onboarding and UI state under one private key and forwards parent-frame replies', async () => {
  const html = agy.tabHtml('http://127.0.0.1:4100/c/conv1#t=bt', 'http://127.0.0.1:4100', { conversation: 'conv1' });
  assert.ok(html.includes('/StorageGetItems') && html.includes('/StorageUpdateItems') && html.includes("type:'agyStorage'"));
  assert.ok(html.includes("ev.data.type==='agyStorageReply'&&ev.origin===window.origin&&ev.source!==frame"));

  const backing = new Map();
  const storage = {
    get: (k, def) => (backing.has(k) ? backing.get(k) : def),
    update: async (k, v) => { backing.set(k, v); },
  };
  assert.equal(await agy.handleStorage({ type: 'other' }, storage), undefined);
  assert.equal(await agy.handleStorage({ type: 'agyStorage', rpcPath: '/Other' }, storage), undefined);

  const up = await agy.handleStorage({
    type: 'agyStorage', requestId: 'r1', rpcPath: '/exa.WebviewService/StorageUpdateItems',
    payload: { items: { onboarded: '1', theme: 'dark', ignored: 42 } },
  }, storage);
  assert.deepEqual(up, {
    type: 'agyStorageReply',
    response: { type: 'postmessage-rpc', channel: 'agy-ext-extension-api', source: 'antigravity-extension', requestId: 'r1', rpcPath: '/exa.WebviewService/StorageUpdateItems', error: false, payload: {} },
  });
  assert.deepEqual([...backing.keys()], [agy.STORAGE_KEY], 'never writes iframe keys as raw Memento keys');

  const filtered = await agy.handleStorage({
    type: 'agyStorage', requestId: 'r2', rpcPath: '/exa.WebviewService/StorageGetItems',
    payload: { keys: ['onboarded', 'missing'] },
  }, storage);
  assert.deepEqual(filtered.response.payload, { items: { onboarded: '1' } });

  await agy.handleStorage({
    type: 'agyStorage', requestId: 'r3', rpcPath: '/exa.WebviewService/StorageUpdateItems',
    payload: { keysToDelete: ['theme'] },
  }, storage);
  const all = await agy.handleStorage({
    type: 'agyStorage', requestId: 'r4', rpcPath: '/exa.WebviewService/StorageGetItems', payload: {},
  }, storage);
  assert.deepEqual(all.response.payload, { items: { onboarded: '1' } });

  const broken = await agy.handleStorage({
    type: 'agyStorage', requestId: 'r5', rpcPath: '/exa.WebviewService/StorageUpdateItems',
    payload: { items: { a: '1' } },
  }, { get: () => ({}), update: async () => { throw new Error('disk full'); } });
  assert.equal(broken.response.error, true);
});

test('Orchestrator prefers Gemini Helium as default executor when offered and ignores stale standalone effort', async () => {
  const configs = [...MODELS,
    { modelId: 'gemini-pro-orchestrator-neon', modelOrAlias: { model: 'ORCH_NEON' } },
    { modelId: 'gemini-4-neon-xhigh', modelOrAlias: { model: 'NEON_XHIGH' } },
    { modelId: 'gemini-helium-high', modelOrAlias: { model: 'HELIUM_HIGH' } },
    { modelId: 'gemini-helium-medium', modelOrAlias: { model: 'HELIUM_MEDIUM' } },
    { modelId: 'gemini-4-hydrogen-high', modelOrAlias: { model: 'HYDROGEN_HIGH' } }];
  const all = {};
  const f = fakeHost({
    GetCascadeModelConfigData: { clientModelConfigs: configs }, SendUserCascadeMessage: {}, UpdateConversationAnnotations: {},
    ListProjects: { projectIds: ['root'] }, ReadProjects: { projects: [{ id: 'root', projectResources: { resources: [{ folderUri: 'file:///c%3A/work/Repo' }] } }] },
    StartCascade: () => { all.c1 = summary(WT_FOLDER, { meta: { projectId: 'root' } }); return { cascadeId: 'c1' }; },
    GetAllCascadeTrajectories: () => ({ trajectorySummaries: all }),
  });
  const panel = agy.create(f.host);
  await panel.begin({ folder: WORKTREE, repository: REPO, model: 'gemini-pro-orchestrator-neon', effort: 'high' });
  await panel.send('c1', 'Default orch.', { model: 'gemini-pro-orchestrator-neon', effort: 'high' });
  assert.deepEqual(f.posts.at(-1).request.cascadeConfig, { plannerConfig: { planModel: 'ORCH_NEON' } });

  await panel.send('c1', 'Custom efforts.', {
    model: 'gemini-pro-orchestrator-neon',
    effort: 'high',
    orchestrator: { plannerEffort: 'xhigh', executorEffort: 'medium' },
  });
  assert.deepEqual(f.posts.at(-1).request.cascadeConfig, {
    plannerConfig: { planModel: 'NEON_XHIGH', planExecuteConfig: { executionModel: 'HELIUM_MEDIUM' } },
  });
});

test('extraLinks propagate swarm/subagent activity and stop cancels disk-linked workers without reviving killed parents', async () => {
  const answers = {
    trajectorySummaries: {
      coord: summary('c:/w/a'),
      killedCoord: { ...summary('c:/w/b'), killed: true },
      worker: summary('c:/w/a', { running: true }),
      killedWorker: summary('c:/w/b', { running: true }),
      metaChild: summary('c:/w/c', { running: true, meta: { parentConversationId: 'metaParent' } }),
      metaParent: summary('c:/w/c'),
      parkedWorker: summary('c:/w/a'),
    },
  };
  const extraLinks = new Map([
    ['worker', 'coord'],
    ['killedWorker', 'killedCoord'],
    ['metaChild', 'coord'], // must not overwrite existing trajectoryMetadata parent
    ['parkedWorker', 'coord'],
  ]);
  const convs = agy.conversationsFrom(answers, 'win32', extraLinks);
  assert.equal(convs.get('coord').running, true, 'disk-linked running worker keeps idle coordinator running');
  assert.equal(convs.get('worker').parent, 'coord');
  assert.equal(convs.get('killedCoord').running, false, 'killed parent must never be revived');
  assert.equal(convs.get('metaChild').parent, 'metaParent', 'trajectoryMetadata parent takes precedence over extraLinks');
  assert.equal(convs.get('metaParent').running, true);

  const plain = agy.conversationsFrom(answers, 'win32');
  const propagated = agy.propagateParentLinks(plain, extraLinks);
  assert.equal(plain.get('coord').running, false, 'propagateParentLinks does not mutate input map');
  assert.equal(propagated.get('coord').running, true);
  assert.equal(propagated.get('killedCoord').running, false);

  const f = fakeHost({ GetAllCascadeTrajectories: answers, CancelCascadeInvocation: {} });
  await agy.create(f.host).stop('coord', extraLinks);
  assert.deepEqual(f.posts.filter((p) => p.op === 'CancelCascadeInvocation').map((p) => p.request.cascadeId), ['worker', 'coord']);
});

test('createAgyDiskScanner tracks active vs parked swarm workers, nested subagents, killed overrides, and caches by mtime/size', () => {
  const fs = require('fs');
  const os = require('os');
  const path = require('path');
  const helpers = require('../host/helpers.js');
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'entomatica-agy-scan-'));
  try {
    const store = path.join(tmp, 'agy');
    const writeJson = (rel, val) => {
      const full = path.join(store, rel);
      fs.mkdirSync(path.dirname(full), { recursive: true });
      fs.writeFileSync(full, JSON.stringify(val), 'utf8');
      return full;
    };
    const membersFile = writeJson('brain/coord1/.system_generated/swarm/members.json', {
      title: 'Swarm',
      members: {
        coordinator: { conversation_id: 'coord1', role: 'coordinator', phase: 'RUNNING', wake_mode: 'mentions', killed: false },
        active: { conversation_id: 'sw-active', role: 'worker', phase: 'RUNNING', wake_mode: 'working', killed: false },
        parkedMentions: { conversation_id: 'sw-mentions', role: 'worker', phase: 'RUNNING', wake_mode: 'mentions', killed: false },
        parkedWaiting: { conversation_id: 'sw-waiting', role: 'worker', phase: 'WAITING', wake_mode: 'working', killed: false },
        stopped: { conversation_id: 'sw-stopped', role: 'worker', phase: 'STOPPED', killed: false },
        killed: { conversation_id: 'sw-killed', role: 'worker', phase: 'KILLED', killed: true },
        staleKilled: { conversation_id: 'sw-sub-killed', role: 'worker', phase: 'RUNNING', wake_mode: 'working', killed: false },
        nestedHelper: { conversation_id: 'sw-helper', role: 'worker', phase: 'RUNNING', wake_mode: 'working', killed: false },
      },
    });
    writeJson('brain/coord1/.system_generated/subagents/sw-sub-killed.json', {
      conversationId: 'sw-sub-killed', state: 'SUBAGENT_STATE_KILLED',
    });
    writeJson('brain/sw-active/.system_generated/subagents/sw-helper.json', {
      conversationId: 'sw-helper', state: 'SUBAGENT_STATE_ALIVE',
    });

    const scanner = helpers.createAgyDiskScanner();
    const env = { ENTOMATICA_AGY_HOME: store };
    assert.deepEqual(helpers.agyStoreDirs(env), [store]);

    const res1 = scanner.scan(['coord1'], { env });
    assert.deepEqual([...res1.diskActive].sort(), ['sw-active', 'sw-helper']);
    assert.equal(res1.extraLinks.get('sw-active'), 'coord1');
    assert.equal(res1.extraLinks.get('sw-helper'), 'sw-active', 'nested subagent link takes precedence over flat members.json');
    assert.equal(res1.extraLinks.get('sw-mentions'), 'coord1', 'parked workers remain linked for RPC propagation');
    assert.equal(res1.extraLinks.get('sw-waiting'), 'coord1');
    assert.equal(res1.extraLinks.get('sw-stopped'), 'coord1', 'stopped worker keeps parent edge to avoid orphan leak');
    assert.equal(res1.extraLinks.get('sw-killed'), 'coord1', 'killed worker keeps parent edge to avoid orphan leak');
    assert.equal(res1.extraLinks.get('sw-sub-killed'), 'coord1', 'subagent-killed worker keeps parent edge to avoid orphan leak');
    assert.deepEqual([...res1.killedIds].sort(), ['sw-killed', 'sw-stopped', 'sw-sub-killed']);

    const transientRpc = agy.conversationsFrom({
      trajectorySummaries: {
        coord1: summary('c:/w/a'),
        'sw-killed': summary('c:/w/a', { running: true }),
        'sw-sub-killed': summary('c:/w/a', { running: true }),
      },
    }, 'win32', res1.extraLinks, res1.killedIds);
    assert.equal(transientRpc.get('coord1').running, false, 'disk-killed workers must never revive parent even if RPC transiently says running');
    assert.equal(transientRpc.get('sw-killed').parent, 'coord1');
    assert.deepEqual(helpers.selectActiveAgyConversations(transientRpc, 'c:/w/a', 'win32', new Set(), { extraLinks: res1.extraLinks, diskActive: new Set(), killedIds: res1.killedIds }), [], 'disk-killed workers must never leak top-level or wake idle coordinator');
    assert.equal(agy.propagateParentLinks(agy.conversationsFrom({
      trajectorySummaries: { coord1: summary('c:/w/a'), 'sw-killed': summary('c:/w/a', { running: true }) },
    }, 'win32'), res1.extraLinks, res1.killedIds).get('coord1').running, false);

    assert.equal(helpers.hasDiskActiveInSubtree('coord1', res1.diskActive, res1.extraLinks, new Map(), res1.killedIds), true);
    assert.equal(helpers.hasDiskActiveInSubtree('coord1', res1.diskActive, res1.extraLinks, new Map([['coord1', { killed: true }]]), res1.killedIds), false);
    assert.equal(helpers.hasDiskActiveInSubtree('coord1', new Set(['sw-active']), res1.extraLinks, new Map([['sw-active', { cancelled: true }]]), res1.killedIds), false);
    assert.equal(helpers.hasDiskActiveInSubtree('coord1', new Set(['sw-grand']), new Map([['sw-mid', 'coord1'], ['sw-grand', 'sw-mid']]), new Map(), new Set(['sw-mid'])), false, 'killed intermediate must not bridge active grandchild');

    // Updating members.json invalidates the cache and releases the coordinator when workers park.
    writeJson('brain/coord1/.system_generated/swarm/members.json', {
      title: 'Swarm',
      members: {
        coordinator: { conversation_id: 'coord1', role: 'coordinator', phase: 'RUNNING', wake_mode: 'mentions', killed: false },
        active: { conversation_id: 'sw-active', role: 'worker', phase: 'RUNNING', wake_mode: 'mentions', killed: false },
      },
    });
    const future = new Date(Date.now() + 2000);
    fs.utimesSync(membersFile, future, future);
    const res2 = scanner.scan(['coord1'], { env });
    assert.deepEqual([...res2.diskActive], []);
    assert.equal(helpers.hasDiskActiveInSubtree('coord1', res2.diskActive, res2.extraLinks, new Map()), false);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('conversationsFrom tags CLI and nonTopLevel trajectories and selectActiveAgyConversations excludes them', () => {
  const helpers = require('../host/helpers.js');
  const convs = agy.conversationsFrom({
    trajectorySummaries: {
      panelTop: summary('c:/w/a', { running: true, meta: { appDataDir: 'antigravity' } }),
      cliTop: summary('c:/w/a', { running: true, meta: { source: 'CORTEX_TRAJECTORY_SOURCE_CLI', appDataDir: 'antigravity-cli' } }),
      cliTopField: summary('c:/w/a', { running: true }),
      nonTop: summary('c:/w/a', { running: true }),
    },
  }, 'win32');
  // Test top-level field parsing via explicit raw object.
  const raw = agy.conversationsFrom({
    trajectorySummaries: {
      panelTop: { status: 'CASCADE_RUN_STATUS_RUNNING', workspaces: [{ workspaceFolderAbsoluteUri: 'file:///c:/w/a' }], appDataDir: 'antigravity' },
      cliBySource: { status: 'CASCADE_RUN_STATUS_RUNNING', workspaces: [{ workspaceFolderAbsoluteUri: 'file:///c:/w/a' }], source: 'CORTEX_TRAJECTORY_SOURCE_CLI' },
      cliByDir: { status: 'CASCADE_RUN_STATUS_RUNNING', workspaces: [{ workspaceFolderAbsoluteUri: 'file:///c:/w/a' }], trajectoryMetadata: { appDataDir: 'antigravity-cli' } },
      nonTopTop: { status: 'CASCADE_RUN_STATUS_RUNNING', workspaces: [{ workspaceFolderAbsoluteUri: 'file:///c:/w/a' }], nonTopLevel: true },
      nonTopMeta: { status: 'CASCADE_RUN_STATUS_RUNNING', workspaces: [{ workspaceFolderAbsoluteUri: 'file:///c:/w/a' }], trajectoryMetadata: { nonTopLevel: true } },
    },
  }, 'win32');
  assert.equal(convs.get('cliTop').isCli, true);
  assert.equal(raw.get('panelTop').isCli, undefined);
  assert.equal(raw.get('cliBySource').isCli, true);
  assert.equal(raw.get('cliByDir').isCli, true);
  assert.equal(raw.get('nonTopTop').nonTopLevel, true);
  assert.equal(raw.get('nonTopMeta').nonTopLevel, true);

  const selected = helpers.selectActiveAgyConversations(raw, 'c:/w/a', 'win32', new Set(['cliBySource', 'nonTopTop']));
  assert.deepEqual(selected.map((x) => x.id).sort(), ['cliBySource', 'panelTop']);
  assert.equal(selected.find((x) => x.id === 'cliBySource').open, true, 'open tab CLI session remains selectable');
  assert.equal(selected.some((x) => x.id === 'cliByDir'), false, 'unopened CLI session must not adopt as panel');
  assert.equal(selected.some((x) => x.id === 'nonTopTop'), false, 'nonTopLevel must never adopt even if open');
  assert.equal(selected.some((x) => x.id === 'nonTopMeta'), false, 'nonTopLevel metadata must never adopt');
});
