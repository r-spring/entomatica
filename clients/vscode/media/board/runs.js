// Entomatica board page: Governed Runs & Milestone Council (F73-F76, F111-F114).
// Shows a run's status, approved caps, standing/council members, Pause/Resume/Stop/Archive
// controls, readiness checklist, council verdicts, and Export evidence action.
// Every action posts a message to the extension host only on explicit user click; nothing is
// approved, pushed, stopped or exported automatically. Zero unsanitized innerHTML: every node is
// built with safe DOM creation (`el` / `createElement` + `textContent`).
//
// SOURCE: adapted from the run lifecycle actions and council presentation concepts in
// src/orchestrator.ts, src/council.ts and
// src/run-record.ts (r-spring/entomatical, branch development/entomatica,
// revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file;
// see board/LICENSE). Changes: new standalone pure-helper + safe-DOM board section loadable in
// Node (`module.exports`) and in the VS Code webview (`window.BoardRuns`).
(function (root) {
  'use strict';

  const RUN_STATES = ['planned', 'active', 'paused', 'stopped', 'archived'];
  const VERDICTS = ['pass', 'concerns', 'fail'];

  const STATE_META = {
    planned: { label: 'Planned', tone: 'queued' },
    active: { label: 'Active', tone: 'running' },
    paused: { label: 'Paused', tone: 'needs' },
    stopped: { label: 'Stopped', tone: 'err' },
    archived: { label: 'Archived', tone: 'done' },
  };

  const VERDICT_META = {
    pass: { label: 'Pass', tone: 'ok' },
    concerns: { label: 'Concerns', tone: 'warn' },
    fail: { label: 'Fail', tone: 'err' },
    pending: { label: 'Pending', tone: 'queued' },
  };

  const shortHash = (s) => (typeof s === 'string' && s.length > 12 ? s.slice(0, 12) : String(s || ''));
  const isChildTask = (t) => !!t && t.role !== 'root';
  const isOpenTask = (t) => isChildTask(t) && t.state !== 'done' && t.state !== 'cancelled';

  function runStatusInfo(run) {
    const state = run && STATE_META[run.state] ? run.state : 'planned';
    const meta = STATE_META[state];
    const plan = run && run.plan ? run.plan : null;
    const approved = !!plan;
    let watchersLabel = 'Watchers: unapproved';
    if (plan) {
      if (!plan.watchers || !plan.watchers.enabled) watchersLabel = 'Watchers: off';
      else if (run.watchers_suspended) watchersLabel = 'Watchers: suspended';
      else watchersLabel = 'Watchers: on';
    }
    return {
      state,
      label: meta.label,
      tone: meta.tone,
      approved,
      watchersLabel,
      watchersSuspended: !!(run && run.watchers_suspended),
      profile: run && run.profile ? String(run.profile) : '',
    };
  }

  function runCapsSummary(run, tasks) {
    const list = Array.isArray(tasks) ? tasks : [];
    const children = list.filter(isChildTask);
    const open = children.filter(isOpenTask).length;
    const running = children.filter((t) => t.state === 'running').length;
    const total = children.length;
    const caps = run && run.plan && run.plan.caps ? run.plan.caps : null;
    if (!caps) {
      return {
        approved: false,
        open,
        running,
        total,
        maxOpen: null,
        maxTotal: null,
        maxDepth: null,
        maxRunning: null,
        items: [{ key: 'plan', label: 'Plan', text: 'Awaiting user approval', hot: false }],
      };
    }
    const items = [
      { key: 'open', label: 'Open', text: `${open} / ${caps.max_open}`, hot: open >= caps.max_open },
      { key: 'running', label: 'Running', text: `${running} / ${caps.max_running}`, hot: running >= caps.max_running },
      { key: 'total', label: 'Total', text: `${total} / ${caps.max_total}`, hot: total >= caps.max_total },
      { key: 'depth', label: 'Max depth', text: String(caps.max_depth), hot: false },
    ];
    if (run.plan.watchers && run.plan.watchers.enabled) {
      const w = run.plan.watchers;
      items.push({
        key: 'watchers',
        label: 'Watchers',
        text: `>${w.pending_threshold} pending · max ${w.max_watchers} (${w.per_watcher_cap}/ea)`,
        hot: !!run.watchers_suspended,
      });
    }
    return {
      approved: true,
      open,
      running,
      total,
      maxOpen: caps.max_open,
      maxTotal: caps.max_total,
      maxDepth: caps.max_depth,
      maxRunning: caps.max_running,
      items,
    };
  }

  function runLifecycleActions(run, tasks) {
    const state = run && STATE_META[run.state] ? run.state : 'planned';
    const approved = !!(run && run.plan);
    const openChildren = (Array.isArray(tasks) ? tasks : []).filter(isOpenTask).length;
    return [
      {
        id: 'pause',
        label: 'Pause',
        action: 'pauseRun',
        kind: 'b-sec',
        disabled: state !== 'active',
        reason: state === 'active' ? 'Pause run (preserves branches & worktrees)' : `Cannot pause while ${state}`,
      },
      {
        id: 'resume',
        label: 'Resume',
        action: 'resumeRun',
        kind: 'b-pri',
        disabled: !(approved && (state === 'paused' || state === 'stopped')),
        reason: !approved
          ? 'Plan must be approved by user first'
          : state === 'paused' || state === 'stopped'
            ? 'Resume run and lift watcher suspension'
            : `Cannot resume while ${state}`,
      },
      {
        id: 'stop',
        label: 'Stop',
        action: 'stopRun',
        kind: 'b-danger',
        disabled: state === 'stopped' || state === 'archived',
        reason: state === 'stopped' || state === 'archived'
          ? `Already ${state}`
          : 'Stop run (preserves branches & worktrees; returns watched cards)',
      },
      {
        id: 'archive',
        label: 'Archive',
        action: 'archiveRun',
        kind: 'b-sec',
        disabled: state === 'archived' || (state !== 'stopped' && openChildren > 0),
        reason: state === 'archived'
          ? 'Already archived'
          : state !== 'stopped' && openChildren > 0
            ? `${openChildren} child card(s) still open`
            : 'Archive run record (branches & worktrees stay intact)',
      },
    ];
  }

  function councilSummary(outcome, members) {
    const memberList = Array.isArray(members) ? members : [];
    const judgments = outcome && Array.isArray(outcome.judgments) ? outcome.judgments : [];
    const configured = memberList.length > 0 || !!outcome;
    if (!configured) {
      return {
        configured: false,
        verdict: null,
        label: 'Not configured',
        tone: 'queued',
        overridden: false,
        digestShort: '',
        commitShort: '',
        pending: [],
        reasons: [],
        passWeight: 0,
        totalWeight: 0,
        rows: [],
      };
    }
    const rawVerdict = outcome && VERDICTS.includes(outcome.verdict) ? outcome.verdict : 'pending';
    const meta = VERDICT_META[rawVerdict] || VERDICT_META.pending;
    const byMember = new Map(judgments.map((j) => [j.member, j]));
    const rows = [];
    const seen = new Set();
    for (const m of memberList) {
      seen.add(m.id);
      const j = byMember.get(m.id) || null;
      const v = j && VERDICTS.includes(j.verdict) ? j.verdict : 'pending';
      rows.push({
        id: m.id,
        role: m.role || 'reviewer',
        provider: m.provider || '',
        model: m.model || '',
        effort: m.effort || '',
        required: !!m.required,
        hasMeta: true,
        weight: typeof m.weight === 'number' ? m.weight : 1,
        verdict: v,
        verdictLabel: (VERDICT_META[v] || VERDICT_META.pending).label,
        verdictTone: (VERDICT_META[v] || VERDICT_META.pending).tone,
        rationale: j && j.rationale ? String(j.rationale) : '',
      });
    }
    for (const j of judgments) {
      if (seen.has(j.member)) continue;
      const v = VERDICTS.includes(j.verdict) ? j.verdict : 'pending';
      rows.push({
        id: j.member,
        role: 'member',
        provider: '',
        model: '',
        effort: '',
        required: false,
        hasMeta: false,
        weight: 1,
        verdict: v,
        verdictLabel: (VERDICT_META[v] || VERDICT_META.pending).label,
        verdictTone: (VERDICT_META[v] || VERDICT_META.pending).tone,
        rationale: j.rationale ? String(j.rationale) : '',
      });
    }
    return {
      configured: true,
      verdict: outcome && VERDICTS.includes(outcome.verdict) ? outcome.verdict : null,
      label: outcome && outcome.overridden ? `${meta.label} (override)` : meta.label,
      tone: meta.tone,
      overridden: !!(outcome && outcome.overridden),
      digestShort: shortHash(outcome && outcome.package_digest),
      commitShort: shortHash(outcome && outcome.commit_sha),
      pending: outcome && Array.isArray(outcome.pending) ? outcome.pending.slice() : [],
      reasons: outcome && Array.isArray(outcome.reasons) ? outcome.reasons.slice() : [],
      passWeight: outcome && typeof outcome.pass_weight === 'number' ? outcome.pass_weight : 0,
      totalWeight: outcome && typeof outcome.total_weight === 'number' ? outcome.total_weight : 0,
      rows,
    };
  }

  function readinessChecklist(readiness, report) {
    const items = [];
    const checks = report && report.checks ? report.checks : null;
    if (checks && (checks.passed || checks.failed)) {
      items.push({
        ok: checks.failed === 0 && checks.passed > 0,
        text: `Checks: ${checks.passed} passed, ${checks.failed} failed`,
      });
    }
    const pendingOps = report && Array.isArray(report.pending_ops) ? report.pending_ops : [];
    if (pendingOps.length) {
      items.push({ ok: false, text: `${pendingOps.length} integration op(s) pending recovery` });
    }
    if (!readiness) {
      return {
        checked: false,
        ready: false,
        label: 'Not checked',
        tone: 'queued',
        pushRequested: false,
        items: items.length ? items : [{ ok: false, text: 'Run readiness check before Finish' }],
      };
    }
    const blockers = Array.isArray(readiness.blockers) ? readiness.blockers : [];
    for (const blocker of blockers) items.push({ ok: false, text: String(blocker) });
    if (readiness.ready) {
      items.push({
        ok: true,
        text: readiness.push
          ? 'Ready for Finish (explicit user push selected)'
          : 'Ready for Finish (local only; push is a separate choice)',
      });
    }
    return {
      checked: true,
      ready: !!readiness.ready,
      label: readiness.ready ? 'Ready' : `Blocked (${blockers.length})`,
      tone: readiness.ready ? 'ok' : 'err',
      pushRequested: !!(readiness.ready && readiness.push),
      items,
    };
  }

  function makeNodeFactory(doc) {
    if (!doc && typeof el === 'function') return el;
    const d = doc || (typeof document !== 'undefined' ? document : null);
    if (!d) throw new Error('renderRunSection requires a document or global el()');
    return function safeEl(tag, props = {}, ...kids) {
      const node = d.createElement(tag);
      const { data, attr, ...rest } = props || {};
      for (const [k, v] of Object.entries(rest)) {
        if (v === undefined || v === null) continue;
        if (k === 'textContent') node.textContent = String(v);
        else if (k === 'className') node.className = String(v);
        else if (k === 'disabled') node.disabled = !!v;
        else if (k === 'type' || k === 'title' || k === 'ariaLabel' || k === 'role') {
          const attrName = k === 'ariaLabel' ? 'aria-label' : k;
          if (typeof node.setAttribute === 'function') node.setAttribute(attrName, String(v));
          else node[k] = v;
        } else {
          node[k] = v;
        }
      }
      if (data && node.dataset) {
        for (const [k, v] of Object.entries(data)) if (v != null) node.dataset[k] = String(v);
      }
      if (attr && typeof node.setAttribute === 'function') {
        for (const [k, v] of Object.entries(attr)) if (v != null && v !== false) node.setAttribute(k, String(v));
      }
      const flat = kids.flat(Infinity).filter((k) => k != null && k !== false);
      if (flat.length) {
        if (typeof node.append === 'function') node.append(...flat);
        else for (const child of flat) node.appendChild(typeof child === 'string' ? d.createTextNode(child) : child);
      }
      return node;
    };
  }

  // Safe DOM builder for a card's Governed Run & Council section. Never uses innerHTML.
  function renderRunSection(data, opts = {}) {
    const h = makeNodeFactory(opts.doc);
    const report = data && data.report ? data.report : data || {};
    const run = report.run || null;
    if (!run) {
      return h('section', { className: 'run-sec run-empty', ariaLabel: 'Governed run' },
        h('div', { className: 'run-muted', textContent: 'No governed run attached to this card.' }));
    }
    const tasks = Array.isArray(report.tasks) ? report.tasks : [];
    const status = runStatusInfo(run);
    const caps = runCapsSummary(run, tasks);
    const actions = runLifecycleActions(run, tasks);
    const councilObj = report.council || (data && data.readiness && data.readiness.council) || null;
    const memberList = (Array.isArray(data && data.members) && data.members.length)
      ? data.members
      : (councilObj && Array.isArray(councilObj.members)
        ? councilObj.members
        : (Array.isArray(report.members) ? report.members : []));
    const council = councilSummary(councilObj, memberList);
    const ready = readinessChecklist(data && data.readiness ? data.readiness : null, report);
    const dispatch = typeof opts.onAction === 'function'
      ? opts.onAction
      : (type, payload) => { if (typeof send === 'function') send(type, payload); };

    const head = h('div', { className: 'run-head' },
      h('div', { className: 'run-title-row' },
        h('strong', { className: 'run-title', textContent: run.title || `Run #${run.id}` }),
        h('span', { className: `run-pill tone-${status.tone}`, textContent: status.label })),
      h('div', { className: 'run-chips' },
        status.profile ? h('span', { className: 'run-chip', textContent: `Profile: ${status.profile}` }) : null,
        h('span', {
          className: `run-chip${status.watchersSuspended ? ' warn' : ''}`,
          textContent: status.watchersLabel,
        }),
        h('span', {
          className: `run-chip${status.approved ? ' ok' : ' warn'}`,
          textContent: status.approved ? 'Plan approved (user)' : 'Plan unapproved',
        })));

    const controls = h('div', { className: 'run-actions' },
      ...actions.map((a) => h('button', {
        type: 'button',
        className: `b ${a.kind} run-act`,
        textContent: a.label,
        title: a.reason,
        disabled: a.disabled,
        data: { runAction: a.action },
        onclick: () => { if (!a.disabled) dispatch(a.action, { runId: run.id, root: run.root }); },
      })),
      h('button', {
        type: 'button',
        className: 'b b-sec run-act run-export',
        textContent: 'Export evidence',
        title: 'Export SHA-256 evidence manifest and artifacts',
        data: { runAction: 'exportEvidence' },
        onclick: () => dispatch('exportEvidence', { runId: run.id, root: run.root }),
      }));

    const capsBlock = h('div', { className: 'run-block run-caps' },
      h('h4', { className: 'run-subhead', textContent: 'Caps' }),
      h('div', { className: 'run-cap-grid' },
        ...caps.items.map((item) => h('div', { className: `run-cap${item.hot ? ' hot' : ''}` },
          h('span', { className: 'run-cap-k', textContent: item.label }),
          h('span', { className: 'run-cap-v', textContent: item.text })))));

    const readyBlock = h('div', { className: 'run-block run-ready' },
      h('div', { className: 'run-block-head' },
        h('h4', { className: 'run-subhead', textContent: 'Finish readiness' }),
        h('span', { className: `run-pill tone-${ready.tone}`, textContent: ready.label })),
      h('ul', { className: 'run-list' },
        ...ready.items.map((item) => h('li', { className: `run-check-item ${item.ok ? 'ok' : 'bad'}` },
          h('span', { className: 'run-mark', textContent: item.ok ? '\u2713' : '\u2717' }),
          h('span', { className: 'run-check-text', textContent: item.text })))));

    const memberNodes = council.rows.length
      ? h('ul', { className: 'run-members' },
        ...council.rows.map((m) => {
          const metaText = [
            [m.provider, m.model].filter(Boolean).join('/'),
            m.effort ? `(${m.effort})` : '',
          ].filter(Boolean).join(' ');
          return h('li', { className: 'run-member' },
            h('div', { className: 'run-member-top' },
              h('span', { className: 'run-member-id', textContent: m.id }),
              m.hasMeta ? h('span', { className: 'run-chip', textContent: m.required ? 'required' : 'optional' }) : null,
              metaText ? h('span', { className: 'run-muted', textContent: metaText }) : null,
              h('span', { className: `run-pill tone-${m.verdictTone}`, textContent: m.verdictLabel })),
            m.rationale ? h('div', { className: 'run-rationale', textContent: m.rationale }) : null);
        }))
      : h('div', { className: 'run-muted', textContent: 'No council members configured.' });

    const councilBlock = h('div', { className: 'run-block run-council' },
      h('div', { className: 'run-block-head' },
        h('h4', { className: 'run-subhead', textContent: 'Milestone council' }),
        h('span', { className: `run-pill tone-${council.tone}`, textContent: council.label })),
      council.configured && (council.digestShort || council.commitShort)
        ? h('div', { className: 'run-meta-line', textContent: `Package ${council.digestShort || 'none'} · Commit ${council.commitShort || 'none'}` })
        : null,
      memberNodes);

    const exportNote = data && data.exportStatus
      ? h('div', { className: 'run-export-status', role: 'status', textContent: String(data.exportStatus) })
      : null;

    return h('section', { className: 'run-sec', ariaLabel: 'Governed run', data: { runId: String(run.id), runState: status.state } },
      head, controls, capsBlock, readyBlock, councilBlock, exportNote);
  }

  const runByRoot = new Map();
  const repaintRuns = () => { if (typeof queueRender === 'function') queueRender(); };

  function receive(m) {
    if (!m || typeof m !== 'object') return false;
    const rawRoot = m.root;
    const rootNum = rawRoot !== null && rawRoot !== undefined && String(rawRoot).trim() !== '' ? Number(rawRoot) : NaN;
    const key = Number.isInteger(rootNum) && rootNum > 0 ? String(rootNum) : '';
    const entry = () => {
      const prev = runByRoot.get(key) || { report: null, readiness: null, members: [], exportStatus: '' };
      runByRoot.set(key, prev);
      return prev;
    };
    switch (m.type) {
      case 'runReport': {
        if (!key) return true;
        const cur = entry();
        const rep = m.report || null;
        const members = Array.isArray(m.members)
          ? m.members
          : (rep && rep.council && Array.isArray(rep.council.members)
            ? rep.council.members
            : (rep && Array.isArray(rep.members) ? rep.members : cur.members));
        Object.assign(cur, { report: rep, members });
        repaintRuns();
        return true;
      }
      case 'runReadiness':
        if (!key) return true;
        entry().readiness = m.readiness || null;
        repaintRuns();
        return true;
      case 'runEvidenceExported': {
        if (!key) return true;
        const exportedPath = m.path || m.manifest?.path || m.manifest?.out_dir || '';
        entry().exportStatus = exportedPath ? `Evidence exported to ${exportedPath}` : 'Evidence exported.';
        repaintRuns();
        return true;
      }
      case 'runError':
        if (!key) return true;
        entry().exportStatus = m.error ? String(m.error) : 'Run action failed.';
        repaintRuns();
        return true;
      default:
        return false;
    }
  }

  function section(cardId, opts) {
    const data = runByRoot.get(String(cardId));
    return data && data.report ? renderRunSection(data, opts) : null;
  }

  const api = {
    RUN_STATES,
    VERDICTS,
    runStatusInfo,
    runCapsSummary,
    runLifecycleActions,
    councilSummary,
    readinessChecklist,
    renderRunSection,
    receive,
    section,
    _reset() { runByRoot.clear(); },
  };

  if (typeof module === 'object' && module.exports) {
    module.exports = api;
    return;
  }
  root.BoardRuns = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
