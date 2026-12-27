# Entomatica v0.34.2 — Native Add-on System v2

Entomatica v0.34.2 replaces the experimental v1 add-on pipeline with **Native Add-on System v2**: a capability-gated, local-IPC companion architecture built directly into the Rust engine and VS Code board.

---

## Why we rewrote the add-on system from scratch

Protocol 1 was designed around a single narrow job: running an untrusted, stateless counter inside a Linux-only sandbox with temporary SQLite triggers and one-way lifecycle events. That model broke down as soon as real companions tried to use it:

- **Windows was locked out** because v1 relied on Linux namespaces, Landlock, and seccomp.
- **Only one add-on could attach to one board at a time**, and deleting a task invalidated the entire event stream.
- **Companions couldn't do useful work cleanly.** Analytics engines needed structured usage/outcome telemetry and composer advice; 3D spatial monitor companions needed live process trees, subagent activity, file-clash alerts, and one-click session focus. Without a real protocol, companions had to fall back to brittle provider hooks, duplicate transcript scraping, and extra polling processes.
- **Board databases carried add-on scars** via temporary `entomatica_lifecycle_*` SQLite triggers that required crash cleanup.

v2 throws out the single-purpose sandbox and replaces it with an explicit, user-consented **Add-on Bus** that runs identically on Windows and Linux, carries zero SQLite triggers, incurs zero idle polling overhead, and never makes hidden model calls behind your back.

---

## Architecture highlights

### Bus v2: local, zero-trust IPC

One standalone Rust `entomatica` engine owns the **Add-on Bus**. Managed bundles, standalone companion apps, separate editor extensions, and the VS Code board all speak the same UTF-8 JSON Lines contract:

- **Per-user local transport:** Windows named pipe secured with a current-user-SID DACL, or Linux Unix domain socket (`0600`), discovered from `~/.entomatica/addons/bus.json` (also `0600` / user-SID protected), plus `--stdio` for standalone or test harnesses.
- **Constant-time authentication:** Every connection presents the 256-bit hex token from `bus.json` in its `hello` handshake (5-second deadline, checked in constant time).
- **Strict framing & backpressure:** 256 KiB max frame size, max JSON nesting depth of 24, duplicate-key rejection at every depth, and per-subscriber bounded queues (**1,024 frames** or **32 MiB**) with latest-wins coalescing and explicit `gap` notices on overflow. A slow or crashing add-on can never stall the board or other subscribers.
- **Zero idle overhead & zero DB triggers:** Events broadcast in-process inside the engine. Expensive readers such as process trees (`src/procs.rs`) and agent/activity trees (`src/agents.rs`, `src/activity.rs`) run only while at least one connected add-on subscribes to them.

### 4 tiers, 16 opt-in capabilities

No add-on is auto-discovered from a repository, installed silently, or started before you review and approve its capabilities. Every optional capability defaults **off**.

#### Tier 1 — Sanitized Telemetry (hard privacy wall)
- `telemetry.lifecycle` — opaque scoped IDs, state transitions (`queued|starting|running|review|failed|done`), elapsed duration, and explicit `upsert`/`delete` tombstones.
- `telemetry.shape` — frozen pre-execution task classification (`family`, `operation`, `complexity`, `difficulty`, `ambiguity`, `role`).
- `telemetry.model` — provider, requested/served model, requested/served effort, and permission class.
- `telemetry.usage` — token and latency breakdowns (`input`, `cache_read`, `cache_write`, `output`, `reasoning`, `reasoning_ms`, `elapsed_ms`, `tool_wait_ms`) with explicit measurement methods and `coverage`/`gap`/`version` meta-records.
- `telemetry.outcome` — verdicts (`unreviewed|pass|pass_after_rework|partial|rejected|withdrawn`), check pass/fail counts, rework counts, and interruption class.

**Privacy guarantee:** Tier-1 streams use salted opaque IDs and dedicated typed Rust constructors—never a redacted `Task`. Prompts, task titles, file paths, command lines, account emails, and transcripts never enter a Tier-1 payload.

#### Tier 2 — Rich Local Workspace (trusted local companions)
- `board.tasks` — live task cards, titles, worktrees, branches, parent/subtask trees, dependencies, attention state, and check status.
- `board.processes` — event-driven child-process tree across all 14 `Proc.kind` categories (`asks`, `provider`, `test`, `build`, `server`, `git`, `install`, `mcp`, `browser`, `search`, `script`, `shell`, `session`, `other`), with command lines pre-redacted via `vault::redact_display`.
- `board.activity` — live subagent hierarchy, tool/MCP calls, workspace resource touches, cross-task file clash arcs, and context-window budgets.
- `board.multi` — `boards.list` and `"board_id": "*"` subscriptions across all trusted Entomatica boards on the machine.
- `inspect.ondemand` — pull-only, bounded RPCs (`inspect.conversation`, `inspect.terminal`, `inspect.tool`, `inspect.file_diff`) triggered only when you ask to inspect something, with secret redaction and workspace path validation—no continuous transcript scraping.

#### Tier 3 — Confirmation-Gated Host Actions
- `action.focus` (`focus.session`, `focus.file`) — jumps to an existing session (panel or terminal) or opens a file/diff; never starts or resumes a stopped task.
- `action.advise` (`request.advise` → `advice.publish`) — publishes read-only recommendations to the New Task composer or cards without overriding your model choice.
- `action.propose_plan` (`request.optimize_plan` → `plan.propose`) — validates a draft against Entomatica's Plan v2 schema and loads it into Plan Review for your editing and confirmation; never auto-queues or auto-starts work.
- `action.record_verdict` (`verdict.record`) — records an explicitly user-confirmed verdict or intervention tag back to the board, attributed to `addon:<id>`.

#### Tier 4 — Declarative UI Slots & Sandboxed Panels
- `ui.slots` — mounts validated JSON descriptors into five board surfaces:
  - `bar.pill` (top-bar status pill)
  - `card.badge` (compact task card chip)
  - `composer.advisor` (New Task advisory strip)
  - `composer.action` (New Task action button)
  - `settings.section` (structured controls in Settings)
  Zero raw HTML or script injection enters the board DOM, and every mounted slot registers in `parts.json` so you can toggle or style it individually.
- `ui.panel` — hosts interactive add-on views in a dedicated VS Code `WebviewPanel` (tab, floating window, or sidebar) with a strict Content Security Policy (`connect-src 'none'`), a narrow typed `postMessage` bridge (no direct VS Code, filesystem, or shell APIs), and live `--ea-*` theme CSS variables synced automatically whenever you switch board themes.

---

## Security & formal verification

The add-on subsystem in `src/addons/` splits a **pure, zero-I/O Rust core** (`manifest.rs`, `grants.rs`, `codec.rs`, `projection.rs`, `router.rs`) from the imperative IPC, registry, and process supervisor shell (`registry.rs`, `bus.rs`, `supervisor.rs`, `actions.rs`, `inspect.rs`).

- **Kani bounded proofs** verify core invariants across all five pure modules:
  - `manifest.rs`: strict schema validation, path-traversal and reserved-name rejection, duplicate-capability rejection, and panel/slot consistency.
  - `grants.rs`: fail-closed authorization—missing any required predicate, mismatched `grant_epoch`, or ungranted board/topic always denies access.
  - `codec.rs`: counter bounds (`<= (1 << 53) - 1`), 256 KiB frame ceiling, depth-24 ceiling, duplicate-key rejection, and panic-free parsing.
  - `projection.rs`: bounded lifecycle revisions and strict Tier-1/Tier-2 structural isolation.
  - `router.rs`: monotonic `ack` watermarks (`ack_seq <= sent_seq`) and bounded queue capacity.
- **Instant atomic revocation (`grant_epoch`):** Revoking an add-on or expanding its requested capabilities bumps `grant_epoch`, pushes `grants.changed`, closes active streams, invalidates every cursor, and terminates managed bundles cleanly.
- **Replay-protected snapshots:** Snapshot pagination tokens are bound to a single consistent cut and consumed on first use (`single-use`), preventing cursor replay or torn reads.
- **User-only control plane:** All mutating `entomatica addons` commands enforce `user_only(...)`—no running agent session, task card, or repository config can install, enable, or widen an add-on's grants.
- **Private storage isolation:** Add-on state lives strictly in `~/.entomatica/addons/data/<addon-id>/` outside every repository, with explicit retention options and separate **Delete add-on data** and **Uninstall** controls.

---

## Quickstart CLI

All 14 CLI subcommands work headlessly from any terminal alongside the native **Settings → Add-ons** UI in VS Code:

```sh
# Inspect what an add-on requests before installing
entomatica addons inspect < path/to/manifest.json

# Install a managed bundle or hybrid companion
entomatica addons install path/to/addon-dir

# Enable with explicit optional grants and board scope
entomatica addons enable <addon-id> --grant ui.slots --grant inspect.ondemand --all-boards

# Start, check status, and inspect active grants
entomatica addons start <addon-id>
entomatica addons status <addon-id>
entomatica addons grants <addon-id>

# Run the standalone Add-on Bus without VS Code
entomatica addons bus

# Immediately revoke access (bumps grant_epoch & closes streams)
entomatica addons revoke <addon-id>
```

Full subcommand list: `describe`, `inspect`, `list`, `install`, `enable`, `disable`, `start`, `stop`, `grants`, `status`, `revoke`, `purge-data`, `uninstall`, and `bus`.

---

## Further reading

- [Architecture & lifecycle specification](README.md)
- [Wire schemas, 16-capability matrix & proof obligations](schemas.md)
- [Migration & implementation blueprint](migration.md)
