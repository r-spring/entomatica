# Entomatica add-on protocol

**Draft for review.** The endpoint names below are proposed. No add-on host ships with this document.

## What works today

Trusted local clients can run `entomatica list --json` for a snapshot, `entomatica show ID --json` for task details and `entomatica follow` for a live JSON lines stream. The feed starts with a project path and can include accounts, terminal output and prompts. Read access can disclose private data. Never pipe that feed to an add-on. The host must build a separate projection from typed fields.

## Local preview in development

This source revision adds three JSON commands. The installed release may predate them. Run `entomatica addons describe` to check support and see the protocol version, accepted topics, preview topics and byte limit.

1. Save the following UTF-8 manifest as counter.json without a byte order mark. Use a lowercase dotted ID up to 64 ASCII characters. Each segment begins with a letter and can contain digits and internal hyphens. Versions use three unsigned 32-bit decimal components without leading zeros. All five fields are required. Unknown or duplicate fields and repeated or unknown topics are rejected. Input is limited to 65,536 bytes including whitespace.
2. Pipe it to `addons inspect` to check syntax and print the normalized declaration. This opens no board and verifies neither publisher nor code. No permission is granted.
3. In a trusted, initialized project, the user can preview a single grant. This reads the stored task states once and prints aggregate counts on the user's terminal. No add-on runs. No access survives the command. Keep redirected output private.

```json
{"id":"example.counter","version":"1.0.0","protocol":1,"requires":["task.lifecycle"],"optional":[]}
```

```powershell
Get-Content -Raw counter.json | entomatica addons inspect
Get-Content -Raw counter.json | entomatica addons preview --grant task.lifecycle
```

On Linux use `entomatica addons preview --grant task.lifecycle < counter.json`. Input ends at EOF. Successful commands return exit code zero and one JSON document. On failure discard output and read the diagnostic on standard error.

```json
{"protocol":1,"stage":"local-preview","granted":["task.lifecycle"],"persisted":false,"executed":false,"counts":{"queued":2,"starting":0,"running":1,"review":1,"failed":0,"done":3}}
```

The preview accepts only task.lifecycle. A missing request or any other required topic blocks it. Other known optional topics are omitted. The six counts are stored states, including starting. They reveal workload volume. No task IDs, titles, timestamps or prompts are included. This preview has no subscription, executable package, automatic startup or background collection. The pipe endpoints below remain proposals.

## Rules for every integration

User security and privacy come first. Flexibility and transparency are also mandatory. A release must satisfy all four. An add-on can be removed without breaking core workflows. Every grant, data flow, failure, version and revocation must be visible. No marketplace, model calls, network access, task mutations, executable UI, approval changes or background discovery in v1.

The engine owns the protocol. Terminal and editor clients display the same host state. An add-on may use any implementation language. Ento-zon exercises the interface without receiving special privileges. A second example, a local task counter, needs only lifecycle events.

## Registration and isolation

1. The user selects a package explicitly outside the workspace. Ignore repository manifests, shell commands, hooks and automatic downloads. Inspect a size-limited manifest as data before loading code. Reject duplicate fields, invalid identifiers, unrecognized capabilities and unsupported versions.
2. Bind the grant to a trusted workspace, add-on ID, verified publisher, immutable package digest, protocol version, selected fields and retention choice. Show a sample payload and the reason for each permission. Default off. Changes require fresh approval. Keep grants outside repository control.
3. A process under the same user can read files independently of its protocol permissions. Require an enforced sandbox for hosted execution, with no network, inherited secrets, workspace, account stores, extra handles, shell or subprocesses. Provide only private pipes and bounded scratch space. Verify the loaded bytes against the approved digest. Deny activation if isolation is unavailable. WSL alone does not meet this requirement.
4. Start only on visible user activation. Show running status and a stop control. Recheck trust and grants before every delivery. On revocation, stop delivery, terminate the isolated process tree, invalidate cursors and purge queued data. Offer deletion of stored measurements separately. Explain that previously exported files remain under user control.

Example manifest for a counter, with package identity verified separately by the host:

```json
{"id":"example.counter","version":"1.0.0","protocol":1,"requires":["task.lifecycle"],"optional":[]}
```

## Wire format

Use two private pipes and UTF-8 JSON lines. One object per line, maximum 64 KiB including newline. No listening port. The host initiates the handshake. Requests carry a unique string id per sender, method and params object. A response echoes the id and contains exactly one of result or error. Notifications omit id. Unknown methods fail closed. Ignore optional response fields only when explicitly documented. Never forward unknown input fields. All examples are synthetic.

| Endpoint | Caller | Request and reply | Grant |
|---|---|---|---|
| `hello` | Host | Send protocol, session nonce and grants. Reply with matching protocol, nonce and manifest ID within five seconds. | Approved package |
| `subscribe` | Add-on | Send topics and optional cursor. Reply with accepted topics and stream ID. Reject the whole request if any topic is denied. | Each requested topic |
| `snapshot` | Add-on | Send topic and optional page token. Reply with up to 50 current records, next page token or null and a consistent cursor. | Requested topic |
| `event` | Host | Notify with stream, sequence, topic and record. No direct reply. | Topic still granted |
| `ack` | Add-on | Send stream and highest contiguous sequence persisted or processed. Reply with resume cursor. | Active stream |
| `health` | Host | Send empty object. Reply with state, accepted and dropped counts. | Active session |
| `shutdown` | Host | Send reason code. Reply with empty object and exit. Force termination after two seconds. Immediate termination on revoked trust. | Host only |

### Data dictionary

Every record carries an opaque task ID scoped to the add-on and workspace, a stable event ID and a revision. All identifiers are strings. Times are relative milliseconds. Counters are nonnegative integers. Missing observations use null plus a reason code. No titles, raw text, paths, command arguments, account IDs, provider session IDs, reasoning content or free-form errors.

| Topic and grant | Additional fields allowed |
|---|---|
| `task.lifecycle` | state (queued, running, review, done, failed, cancelled), elapsed_ms |
| `task.shape` | family, operation, complexity and difficulty (1–5), ambiguity, classifier_version, role, parent_id |
| `run.model` | run_id, requested_model, served_model, requested_effort, served_effort, provider, permission_class |
| `turn.usage` | run_id, prompt_id, turn_id, call_id, input, cache_read, cache_write, output, reasoning, reasoning_ms, elapsed_ms, tool_wait_ms, source and missing reason per metric |
| `task.outcome` | verdict, check_pass_count, check_fail_count, correction_count, interruption_class, evidence_kind |

Validate model identifiers against a versioned registry. Map custom labels to unknown. Before implementation freeze the enum registry, required fields and nullability in machine-readable schemas. The host may calculate prompt features locally only with task.shape enabled. Subscribe independently to each topic. Do not expose joined fields across grants.

### Minimal exchange

```json
{"id":"h1","method":"hello","params":{"protocol":1,"nonce":"demo","grants":["task.lifecycle"]}}
{"id":"h1","result":{"protocol":1,"nonce":"demo","id":"example.counter"}}
{"id":"a1","method":"subscribe","params":{"topics":["task.lifecycle"]}}
{"id":"a1","result":{"topics":["task.lifecycle"],"stream":"s1"}}
{"method":"event","params":{"stream":"s1","seq":1,"topic":"task.lifecycle","record":{"task_id":"t1","event_id":"e1","revision":1,"state":"review","elapsed_ms":4200}}}
{"id":"a2","method":"ack","params":{"stream":"s1","seq":1}}
{"id":"a2","result":{"cursor":"c1"}}
{"id":"a3","method":"subscribe","params":{"topics":["turn.usage"]}}
{"id":"a3","error":{"code":"denied","retryable":false}}
```

### Recovery and resource limits

Sequences start at one per stream. Delivery is at least once within the retained window. Deduplicate by event ID and revision. Bind opaque cursors to workspace, package and grant. A snapshot cursor starts replay after its consistent cut. Expired cursors require a fresh snapshot and a visible gap in historical coverage. Snapshots cannot recreate lost turns. Keep at most 256 unacknowledged records per stream in memory. Disconnect slow consumers on overflow without blocking the board. No silent retries or automatic permission expansion.

| Error code | Client action |
|---|---|
| `invalid_request`, `unknown_method`, `unsupported_version` | Correct the client before reconnecting. |
| `denied`, `revoked`, `isolation_unavailable` | Stop. Show the reason locally. |
| `cursor_expired`, `overflow` | Mark the gap and resynchronize after activation. |
| `unavailable` | Report missing coverage. Allow manual retry. |

## Delivery order and release criteria

1. Review the threat model, grant matrix, schemas and sample transcripts. Start with an inert counter and synthetic records. Ship the reference examples and schema version together in the wiki.
2. Implement host-side projection, grant controls and isolation before enabling any add-on. Confirm denied fields are absent on the wire, revocation stops delivery, and missing isolation blocks launch on each target.
3. Demonstrate the same contract in terminal and editor clients with the counter. Cover replay, duplicates, unsupported versions, oversized messages, slow readers and crashes using disposable fixtures. Keep an add-on failure separate from task execution.
4. Connect Ento-zon only after those gates pass. Keep measurement opt-in. Publish compatibility, limitations, changelog and migration steps for each protocol version. Breaking changes require a new major handshake and renewed consent.
