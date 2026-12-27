# Spatial Monitor for Entomatica

Draft 0.1 · Rattle add-on · Design and synthetic examples only

Open **Spatial Monitor** to see which tasks are running, which have reached review and how delegated work fits together. Select a node to inspect it. Press **Ctrl+Enter** to return to the exact session. Closing the monitor leaves every task running.

The first milestone is a Rattle program that reads the adjacent events.jsonl and emits a reproducible scene description. A live monitor depends on two separate host changes — isolated subscriptions and a way to display an add-on's result. Neither ships in the baseline.

## Design sources and decisions

| Source | Decision |
|---|---|
| Original 3D monitor guide, extension, session inspector and collector modules | Preserve spatial navigation, inspection and return to work. Reimplement from behavior. Leave existing installations, hooks, transcripts and settings untouched. |
| Entomatica at 3df4c49, docs/addons.md and src/addons.rs | Protocol authority. Today describe, inspect and preview expose at most six aggregate state counts. No executable launch, scene data or persistent grants. |
| Ento-zon at 57174b0, specs/01-addons.md and 02-engine.md | Follow the proposed isolated transport, synthetic input first and Rattle feasibility gate. Share the host implementation. Spatial Monitor must work without Ento-zon. |
| Ento-zon specifications 03 through 06 | Carry over explicit consent, unknown values and coverage gaps. Omit measurement storage, scoring, model selection and prompt execution. |

Use original Rattle for decoding, state reduction, graph construction, layout ordering and scene serialization. Entomatica's Rust engine remains responsible for trust, grants and delivery. Existing clients draw the scene and own all interaction. No new extension, background collector or provider call. Record source, revision, license and changes before adapting any upstream code or assets.

## W1 · What the user sees

1. Open the monitor for the active board. Before activation show publisher, package version, requested fields with examples, memory-only retention and **Start**. Show **Preview counts** where only preview exists. Never invent individual nodes from totals.
2. Start with a central board hub and six labeled sectors in stored state order — queued, starting, running, review, failed, done. Put each task in exactly one sector. Draw parent links only when authorized. A task may span several runs. Never depict every task as a live agent.
3. Keep a compact header with scope, state counts, coverage, last successful update and **Stop monitor**. Filter by state or available provider. Show visible and total counts. Keep selection and camera stable during updates. Clearing a filter restores hidden nodes.
4. Rotate by dragging, pan by right-dragging and zoom with the wheel. Provide Fit, Reset, reduced motion and a synchronized keyboard list with text state labels. Tab reaches controls, arrows move through rows, Enter inspects and Escape closes the inspector. Use the list alone when 3D rendering is unavailable. Terminal clients show the same rows and coverage.
5. Show state, recorded elapsed time, known parent and available run badges. Use neutral labels for missing grants. Double-click or Ctrl+Enter invokes the host's existing show-session action after checking the selected task still belongs to this board. If no exact session exists, explain why and stay put. Never resume a task or pick a nearby terminal.
6. Closing the last view stops the monitor and clears memory. Provide Stop, Revoke and status independently in the host. Add new visual controls to the shared parts registry. Use the current Entomatica theme.

### Where the original monitor goes further

| Original feature | Proposed path |
|---|---|
| All windows and Other folders | One approved board initially. A later host view may place separately approved boards side by side without sharing identifiers. No process discovery. |
| Agent and subagent trees | Board tasks and explicit parent links only. Provider-internal subagents require their own approved source. |
| Tools, files and MCP connections | Later proposal for scoped resource IDs, kind, operation class and result enum. Require a separate grant and schema review. No names, arguments, URLs, paths or output. |
| Conversation, Terminal, Tool activity, diffs and history | Return to the authorized host session. Keep private content out of the add-on. Embedded inspection would require a separate host design. |
| 17 looks and 21 themes | Start with one spatial layout and list parity. Inventory remaining looks and themes before claiming replacement parity. |

## W2 · Minimum data contract

The adjacent manifest.json is a declaration for inspection. Version 0.1.0 is illustrative. No package is signed or authorized by this file.

| Topic | Effect when granted | When absent |
|---|---|---|
| task.lifecycle · required | Scoped task, stored state and elapsed milliseconds | Refuse activation and clear the scene |
| task.shape · optional | Use scoped parent and role for relationships | Flat layout, no guessed ancestry |
| run.model · optional | Group recognized provider badges by scoped run | Neutral badge, no provider filter |

Show the full fields disclosed by each topic at consent, including unused model or classification fields. Discard unused fields after validation. Default both optional topics off. Never request turn.usage or task.outcome. Do not read follow, board databases, environment, account files, provider logs or project files.

Use only effective topics after hello. Follow the proposed protocol 1 limits of 65,536 bytes including LF, depth 16 and 16 in-flight requests each way. Reject duplicate keys, malformed frames, unknown fields and invalid counters. Use categorical errors without echoing input. Acknowledge only contiguous applied sequences. Respect the host's handshake, health and shutdown deadlines of 5, 5 and 2 seconds respectively.

## W3 · Deterministic scene

Scope all maps to one installation, workspace and grant epoch. Discard them before changing scope. For each granted topic take a snapshot at a retained cut, page to completion and subscribe from that cut. Buffer optional facts until their task exists. Independent cuts cannot establish a simultaneous view.

- Require the host to define one stable current-state identity per task for lifecycle and shape, and per run for model. Revisions increase within that identity. Confirm replacement and removal semantics before live integration. Until then use full snapshot replacement for removals. Never order unrelated event IDs by their spelling or arrival time.
- Keep the highest revision per identity. Same revision and same content is a replay. Same revision with different content is a conflict. Drop older revisions. On conflict or a sequence gap freeze the affected view, flag incomplete coverage and resnapshot. Keep a visible gap marker after recovery. Never infer completion from silence.
- Recompute counts from current nodes. Sort by sector then scoped task ID using byte order. Assign consecutive slots within each sector. Draw only edges with two visible endpoints. Suppress self-links and cyclic ancestry and report incomplete relationships. Keep unresolved parents out of totals.
- Start with a proposed ceiling of 1,024 tasks and 4,096 runs per board. On exhaustion return overflow, mark the view incomplete and offer counts only. Bound all staging and replay buffers within the host budget. Never stall a board write.

### First executable example

Proposed standalone invocation on Linux, using only the adjacent synthetic file.

~~~sh
spatial-monitor scene --stdin < events.jsonl
~~~

Expected logical output after four frames, before client styling and local label resolution.

~~~json
{"through":4,"coverage":"complete","replays":1,"counts":{"queued":1,"starting":0,"running":0,"review":1,"failed":0,"done":0},"nodes":[{"task":"t2","state":"queued","slot":0,"elapsed_ms":0},{"task":"t1","state":"review","slot":0,"elapsed_ms":8500}],"edges":[]}
~~~

Complete here means contiguous input from the start of the synthetic dataset. Live coverage requires a completed initial snapshot. Frame three moves the first task into review. Frame four advances the acknowledgement without adding another task. Empty input without a snapshot means unknown coverage.

## W4 · Missing host interface

Protocol 1 defines no method for returning a scene. Keep manifest.json compatible with inspection. Propose a separately negotiated output contract for the next host revision. Never send an undeclared method to a protocol 1 host.

1. The trusted client opens a view. The engine assigns a view ID and binds it to the running package, grant epoch and approved board. Only that view can receive output.
2. Propose scene.begin, scene.page and scene.commit with view ID, monotonic generation and source cursors. Begin declares totals. Pages carry indexed batches of typed nodes and edges within the frame limit. Commit swaps a complete validated generation atomically. Permit one pending generation. Discard partial, stale, over-budget or out-of-order output.
3. Validate every reference against the granted projection at the cited cuts. Check state, elapsed time, parent relations, badge membership and totals. Allow only bounded integer slots and predefined styles. Reject free text, HTML, scripts, paths, commands and links. A stale cursor triggers refresh. Invalid output leaves the last good view visibly stale.
4. Resolve titles and session targets locally in trusted UI only. Send no selection details back to the add-on. On grant change, stop delivery, invalidate view IDs, clear both displayed and staged data and require a fresh start. On loss of trust terminate immediately. No automatic restart.

## W5 · Delivery gates

| Owner | First deliverable | Exit evidence |
|---|---|---|
| Rattle engine | Pin compiler, prover, runtime, license and runner in an independent package. Begin with the Ento-zon candidate revision 3237c1496bb7566637d2bacf51c67d8c984d4e56 and recheck target support. | Remote Linux x86-64 build reads bounded stdin and emits the example. Report proof coverage separately for bounds, replay idempotence, count conservation and scope separation. Document unsupported primitives before changing language. |
| Host protocol | Resolve current-state IDs, deletions, cursor validation and display negotiation with the add-on host owner. | Synthetic host and standalone scene agree. Missing grants, expired cursors, revocation and invalid scenes leave the board usable. Keep Rust decision logic pure with bounded Kani checks and selective Verus proofs. |
| Client | Render the synthetic scene in the editor and terminal. | Keyboard, filters, focus, reduced motion and fallback list agree. Demonstrate a task moving sectors without losing selection. |
| Integration | Sign and release independently per supported platform after host isolation passes. | Demonstrate visible activity and exact return to session for each claimed provider with user-authorized evidence. Adapter detection alone is insufficient. Automated checks use synthetic records only. |

Keep Windows hosted mode unavailable until a supported payload and isolation are demonstrated. No implicit WSL bridge. If the host lacks subscriptions or scene negotiation, retain preview counts and standalone synthetic replay. Disabling the add-on must leave ordinary board operations and the original monitor installation unchanged.
