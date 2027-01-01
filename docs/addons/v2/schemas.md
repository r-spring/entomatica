# Entomatica Add-on Protocol v2 — Schemas, Capabilities & Verification

Companion to [README.md](README.md) and [migration.md](migration.md). All examples use synthetic identifiers. All Rust pure-core types follow `~/.agents/skills/rust-verified-dev/SKILL.md` (Edition 2024, `resolver = "3"`, `overflow-checks = true`, Kani bounded proofs + selective Verus unbounded proofs).

---

## 1. Manifest v2 (`manifest.json`)

Every managed bundle and registered companion supplies a UTF-8 JSON `manifest.json` (max **65,536 bytes**, no duplicate keys, no unknown fields).

```json
{
  "schema": 2,
  "id": "ento.zon",
  "name": "Ento-zon",
  "version": "0.1.0",
  "description": "Measurement validation, difficulty rubric, and model selection advisor.",
  "publisher": {
    "name": "Example Publisher",
    "ed25519": null
  },
  "mode": "hybrid",
  "entry": {
    "windows-x64": "bin/windows-x64/ento-zon.exe",
    "linux-x64": "bin/linux-x64/ento-zon"
  },
  "requires": [
    "telemetry.lifecycle",
    "telemetry.model",
    "telemetry.usage",
    "telemetry.outcome"
  ],
  "optional": [
    "telemetry.shape",
    "board.multi",
    "action.advise",
    "action.propose_plan",
    "action.record_verdict",
    "ui.slots",
    "ui.panel"
  ],
  "ui": {
    "panels": [
      {
        "id": "dashboard",
        "title": "Ento-zon",
        "entry": "ui/index.html",
        "placement": "tab"
      }
    ],
    "slots": [
      { "id": "status-pill", "mount": "bar.pill" },
      { "id": "draft-advisor", "mount": "composer.advisor" },
      { "id": "optimize-plan", "mount": "composer.action" },
      { "id": "task-badge", "mount": "card.badge" },
      { "id": "settings-pane", "mount": "settings.section" }
    ]
  },
  "storage": {
    "requested": true,
    "retention_options": ["volatile", "7d", "30d", "90d", "keep"],
    "default_retention": "30d"
  }
}
```

### Field validation rules

- `schema`: literal integer `2`.
- `id`: dotted ASCII identifier, `3..=64` chars, lowercase letters/digits/internal hyphens per segment (at least two segments, e.g. `ento.zon`, `example.spatial-monitor`).
- `name`: `1..=64` printable UTF-8 chars. `description`: `0..=280` chars.
- `version`: semver `MAJOR.MINOR.PATCH` (`u32` components, no leading zeros).
- `publisher.ed25519`: `null` (allowed for local/unsigned builds with explicit UI warning) or 64 lowercase hex chars matching the signature in `package.json`.
- `mode`: `"bundle" | "companion" | "hybrid"`.
- `entry`: object mapping target (`"windows-x64" | "linux-x64" | "linux-arm64" | "node"`) to a relative forward-slash path inside the bundle (no `..`, no leading `/`, no symlinks/reparse points, no reserved Windows device names). When `"node"` is provided (e.g. `"node": "addon.js"`), the supervisor spawns `node <addon-dir>/<rel>` directly with no shell across Windows and Linux. May be omitted or empty for `"companion"` mode.
- `requires` / `optional`: arrays of known capability names from Section 2; no duplicates within or across lists.
- `ui.panels[]`: `{ id, title, entry, placement?, placements?, default_placement? }`. Relative `entry` path inside `ui/`; `placement` / `default_placement` / `placements[]` values are `"tab" | "floating" | "sidebar"`. `id` accepts lowercase ASCII letters, digits, hyphens, and underscores. Requires `"ui.panel"` in `requires` or `optional`.
- `ui.slots[]`: `mount` must be one of `bar.pill | card.badge | composer.advisor | composer.action | settings.section`. Requires `"ui.slots"` in `requires` or `optional`.
- `storage.retention_options[]`: subset of `["volatile", "7d", "30d", "90d", "keep"]`. `default_retention` must be in `retention_options`.

---

## 2. Complete 16-Capability Matrix (4 Tiers)

All optional capabilities default **off**. Every capability maps to a typed Rust projection or gated handler.

### Tier 1 — Sanitized Telemetry (opaque scoped IDs, zero private text)

| Capability | Unlocked data / topic | Always excluded | Consent summary shown to user |
|---|---|---|---|
| `telemetry.lifecycle` | Scoped `task_id`, `event_id`, `revision`, `state` (`queued\|starting\|running\|review\|failed\|done`), `elapsed_ms`, `op` (`upsert\|delete`) | Titles, prompts, paths, accounts, raw timestamps | Observe anonymous task state changes and durations. |
| `telemetry.shape` | Frozen pre-execution classification (`family`, `operation`, `complexity` 1–5, `difficulty` 1–5, `ambiguity`, `classifier_version`, `role`, scoped `parent_id`) | Prompt text, excerpts, filenames, content hashes | Observe task type and difficulty scores (no prompt text). |
| `telemetry.model` | Scoped `run_id`, `provider`, `requested_model`, `served_model`, `requested_effort`, `served_effort`, `permission_class` | Credentials, account emails/labels, custom secret strings | Observe which model, effort, and permission class ran. |
| `telemetry.usage` | Scoped `run_id`, `prompt_id`, `turn_id`, `call_id`, `input`, `cache_read`, `cache_write`, `output`, `reasoning`, `reasoning_ms`, `elapsed_ms`, `tool_wait_ms` (each `{value, unit, method, missing_reason}`), plus `coverage`/`gap`/`version` | Tool arguments, tool output, prompt/assistant/reasoning text | Observe token counts, latency breakdowns, and data gaps. |
| `telemetry.outcome` | `verdict` (`unreviewed\|pass\|pass_after_rework\|partial\|rejected\|withdrawn`), `check_pass_count`, `check_fail_count`, `correction_count`, `interruption_class`, `evidence_kind` | Test logs, reviewer identity, private feedback text | Observe pass/miss verdicts, check totals, and rework counts. |

### Tier 2 — Rich Local Workspace (opt-in for trusted local companions)

| Capability | Unlocked data / topic | Always excluded | Consent summary shown to user |
|---|---|---|---|
| `board.tasks` | Full board card metadata: `id`, `title`, `state`, `attempt`, `parent`, `needs`, `provider`, `model`, `effort`, `place`, `attention`, `line`, `worktree`, `branch`, `flag`, `created`, `began`, `updated`, `turned`, `grade`, `has_checks`, `checks`, `goal_mode`, `swarm_mode` | Raw prompt body, account credentials, IPC tokens | Read live task cards, titles, worktrees, and dependencies. |
| `board.processes` | Event-driven process tree from `src/procs.rs`: `task_id`, `attempt`, `watched`, `shared`, `id`, `parent`, `pid`, `program`, `kind` (14 kinds), `doing`, redacted `command`, `state`, `started`, `ended`, `exit` | Unredacted secrets (`vault::redact_display` applied before emit), processes outside session trees | Watch every child process each task starts and what it does. |
| `board.activity` | Subagent tree (`src/agents.rs`), active tool/MCP calls, resource touches (`file\|dir\|url\|mcp` + `read\|write\|search\|call`), cross-task file clash arcs, context budget (`used_tokens`, `limit_tokens`, `percent`, `cue`) | Full conversation prose, full tool output bodies, file contents | Watch subagents, active tools, file touches, clashes, and context usage. |
| `board.multi` | Cross-board access via `boards.list` and `"board_id": "*"` subscriptions across all trusted boards on this machine | Untrusted boards, folders outside `~/.entomatica/boards/` | Access all trusted Entomatica boards (not just one). |
| `inspect.ondemand` | Pull-only RPCs (`inspect.conversation`, `inspect.terminal`, `inspect.tool`, `inspect.file_diff`, `inspect.file_history`, `inspect.activity_replay`) with bounded slices and secret redaction | Continuous background transcript scraping, files outside allowed local paths, credential stores | Load redacted chat, terminal, tool output, diffs, file history, or replay only when you click. |

### Tier 3 — Gated Host Actions (bidirectional, never silent)

| Capability | Unlocked RPC(s) | Hard guardrails | Consent summary shown to user |
|---|---|---|---|
| `action.focus` | `focus.session`, `focus.file`, `open.url` | Focuses an existing session (panel or terminal, scrolled to bottom), opens a workspace or validated local file/diff, or asks user confirmation before opening an `http(s)` URL. Never starts/resumes a task or probes UNC shares. | Jump back to a task's session or open its files when you double-click. |
| `action.advise` | `request.advise` → `advice.publish` | Read-only display badge/card; preserves user's model selection; never switches models or blocks queueing. | Show advisory recommendations in the New Task composer and cards. |
| `action.propose_plan` | `request.optimize_plan` → `plan.propose` | Validates against `src/plans.rs` v2 schema; loads into Plan Review UI only; never auto-queues or auto-starts tasks. | Send a draft plan into Plan Review for your editing and confirmation. |
| `action.record_verdict` | `verdict.record` | Writes verdict (`pass\|partial\|rejected\|withdrawn`) or intervention tag only on explicit user action; logs source `addon:<id>`. | Save a verdict or tag you pick inside the add-on UI back to the board. |

### Tier 4 — UI Extension Points

| Capability | Unlocked surface | Hard guardrails | Consent summary shown to user |
|---|---|---|---|
| `ui.slots` | Declarative JSON descriptors in `bar.pill`, `card.badge`, `composer.advisor`, `composer.action`, `settings.section` | Zero raw HTML/JS injection into the board DOM; every slot registers a row in `parts.json` / Settings so users can hide it. | Add controls and badges inside Entomatica's board UI. |
| `ui.panel` | Dedicated VS Code `WebviewPanel` (tab, floating window, or sidebar) loading local `ui/` bundle assets | Strict CSP, injected `--ea-*` theme CSS variables, typed `postMessage` bridge only (no direct VS Code/fs/shell API). | Open an interactive view inside Entomatica. |

---

## 3. Wire framing and envelope

- **Transport:** Windows named pipe (current-user-SID DACL) or Unix domain socket (`0600`) discovered from `~/.entomatica/addons/bus.json`, plus `--stdio` anonymous pipes for standalone/test harnesses.
- **Encoding:** UTF-8 JSON Lines (one JSON object terminated by `\n`).
- **Limits:**
  - Max frame size: **262,144 bytes (256 KiB)** including `\n` (enforced while reading).
  - Max JSON nesting depth: **24**.
  - Duplicate keys rejected at every depth (including escaped Unicode aliases).
  - Integer counters: `±9_007_199_254_740_991` (`±((1u64 << 53) - 1)`). Finite JSON `f64` floats are accepted; `NaN`/`Infinity` are rejected.
  - Max `ui.panel.post` message payload: **200 KiB** (fits inside the 256 KiB bus frame).
  - Max in-flight requests per sender: **64**.
  - Per-subscriber outbound queue: **1,024 ordered frames** or **32 MiB**, plus latest-wins coalescing for replaceable snapshot keys.
- **Message shapes:**
  - Request: `{"id":"r1","method":"subscribe","params":{...}}`
  - Success reply: `{"id":"r1","result":{...}}`
  - Error reply: `{"id":"r1","error":{"code":"denied","retryable":false,"detail":"optional safe host message"}}`
  - Notification (no `id`): `{"method":"event","params":{...}}`
- **Error codes:** `invalid_request`, `unknown_method`, `unsupported_version`, `unauthorized`, `denied`, `revoked`, `not_found`, `cursor_expired`, `gap`, `overflow`, `busy`, `unavailable`.

---

## 4. Full RPC and notification catalog

### 4.1 Handshake & control

| Method | Direction | Params / Result summary |
|---|---|---|
| `hello` | Add-on → Host | **Params:** `{ protocol: 2, token, addon_id, version, mode, nonce }`. **Result:** `{ protocol: 2, nonce, host_version, grant_epoch, effective_grants[], board_scope, data_dir, retention, boards[], ui_host }` (5 s deadline; constant-time token check). |
| `health` | Host ↔ Add-on | Every 10 s heartbeat. Returns `{ state: "active"|"paused"|"stale", lag, accepted, dropped, last_error }`. |
| `grants.changed` | Host → Add-on | Notification: `{ grant_epoch, effective_grants[], board_scope, reason: "updated"|"revoked" }`. Client drops revoked views immediately. |
| `shutdown` | Host → Add-on | `{ reason: "stop"|"disable"|"revoke"|"uninstall"|"host_exit" }`. Reply `{}` and exit within 2 s. |

### 4.2 Multi-board & streaming subscriptions

| Method | Direction | Params / Result summary |
|---|---|---|
| `boards.list` | Add-on → Host | Requires `board.multi` (otherwise returns only assigned single board). Result: `{ boards: [{ board_id, name, path, path_label, active, trusted, task_count }] }`. Every trusted board is listed; `active` is `true` while a window shows the board or a task on it is running. |
| `subscribe` | Add-on → Host | **Params:** `{ board_id: "<id>" | "*", topics: [...], cursor?: "<tok>" }`. Accepts both stream cursors (`e<epoch>:<stream>:q<seq>`) and `snapshot` `cut_cursor` (`e<epoch>:cut:<n>`), replaying buffered events since the cursor when available. Denies entire request if any topic or board scope is unauthorized. Result: `{ stream, board_id, topics[], grant_epoch }`. |
| `unsubscribe` | Add-on → Host | **Params:** `{ stream }`. Result: `{}`. |
| `snapshot` | Add-on → Host | **Params:** `{ board_id: "<id>" | "*", topic, page?: "<tok>", limit?: 1..200 }`. Supports `"*"` across all trusted boards when `board.multi` is granted (every record carries `board_id`). Result: `{ records[], next: "<tok>"|null, cut_cursor, grant_epoch }`. Single consistent cut; page tokens single-use. |
| `event` | Host → Add-on | Notification: `{ stream, seq, board_id, topic, op: "upsert"|"delete", revision, grant_epoch, record }`. `seq` starts at 1 per stream. Emitted live by the bus multi-board pump only for topics with active subscribers. |
| `ack` | Add-on → Host | **Params:** `{ stream, seq }`. Idempotent highest contiguous processed sequence. Result: `{ cursor }`. Rejects future/foreign seq. |
| `gap` | Host → Add-on | Notification: `{ stream, topic, reason: "overflow"|"cursor_expired"|"adapter_drift"|"host_restart", lost_estimate: u64|null }`. |

### 4.3 Pull inspection (`inspect.ondemand`)

| Method | Direction | Params / Result summary |
|---|---|---|
| `inspect.conversation` | Add-on → Host | `{ board_id, task_id, agent_id?, cursor?, limit?: 1..200, direction?: "forward"\|"backward" }` → `{ entries: [{ o, i, at, kind, name, call, text, error, size }], thoughts: [{ at, text, cut? }], recorded_thoughts, unrecorded_thoughts, direction, more, next, truncated }`. Omitting `agent_id` (or `"main"`/`"task:<id>"`) inspects the **main task transcript** (falling back to board turns); passing a subagent ID inspects that subagent. `direction: "backward"` paginates newest-first for "Load earlier" UX. |
| `inspect.terminal` | Add-on → Host | `{ board_id, task_id, lines?: 1..2000 }` → `{ lines[], commands: [{ call_id?, command, output?, error, at?, end? }], source: "pty"\|"transcript"\|"processes"\|"none", redacted: true, live, note? }`. Reads live held PTY screen via `attach::screen_at` first, always extracts redacted shell command/output pairs from the task transcript, and falls back to process logs only when neither exists. |
| `inspect.tool` | Add-on → Host | `{ board_id, task_id, call_id }` → `{ call_id, name, input_redacted, output_redacted, structured_patch?, error, duration_ms, truncated }`. Searches both the main task transcript and all subagents. |
| `inspect.file_diff` | Add-on → Host | `{ board_id, task_id, path }` → `{ path, status: "added"\|"modified"\|"deleted", hunks[], truncated }`. Covers committed branch changes vs merge-base, staged changes, unstaged changes, and untracked new files inside the task workspace. |
| `inspect.file_history` | Add-on → Host | `{ board_id, task_id?, path, outside_worktree?: bool, limit?: 1..100 }` → `{ path, edits: [{ task_id, agent_id?, label, tool?, at?, diff? }], truncated }`. Newest-first chronological edits across native file tools and shell-command writes (via `shell_paths`) for the task + subagents (or across recent board tasks when `task_id` is omitted). |
| `inspect.activity_replay` | Add-on → Host | `{ board_id, task_id, limit?: 1..2000 }` → `{ board_id, task_id, provider, title, state, records[], truncated }`. Chronological reconstruction of canonical `board.activity` (`agent`, `call`, `resource`, `context`) records from an ended or live task's transcript and board events. |

### 4.4 Bidirectional actions, UI host bridge, & control RPCs

| Method | Direction | Capability / Role | Summary |
|---|---|---|---|
| `focus.session` | Add-on → Host | `action.focus` | `{ board_id, task_id, agent_id? }` → `{ focused, place, dispatched }`. Dispatches `{ op: "focus.session", board_id, task_id, agent_id?, place, provider?, session?, cwd }` to connected `ui_host` clients. |
| `focus.file` | Add-on → Host | `action.focus` | `{ board_id, task_id?, path, mode?: "open"\|"diff", line?, column?, outside_worktree?: bool }` → `{ opened, dispatched }`. Validates workspace containment (or strict local non-UNC path when `outside_worktree: true`) and dispatches `{ op: "focus.file", ..., resolved_path, diff }` to `ui_host`. |
| `open.url` | Add-on → Host | `action.focus` | `{ url, board_id?, task_id? }` → `{ requested, dispatched }`. Validates `http://` or `https://` with no embedded credentials; `ui_host` prompts explicit user confirmation before opening externally. |
| `request.advise` | Host → Add-on | `action.advise` | `{ request_id, board_id, draft_rev, features, available_candidates[] }`. Sent when the user edits/opens the composer or clicks Refresh Advice. |
| `advice.publish` | Add-on → Host | `action.advise` | `{ request_id?, board_id, target: "composer" \| { task_id }, decision }` → `{ published, dispatched }`. |
| `request.optimize_plan` | Host → Add-on | `action.propose_plan` | `{ request_id, board_id, draft_rev, draft_structure, constraints, available_candidates[] }`. Triggered ONLY when user clicks **Optimize Plan**. |
| `plan.propose` | Add-on → Host | `action.propose_plan` | `{ request_id, board_id, draft_rev, plan_v2, rationale_sidecar }` → `{ accepted, draft_only, dispatched }`. Validated via `plans::validate`. |
| `verdict.record` | Add-on → Host | `action.record_verdict` | `{ board_id, task_id, verdict: "pass"\|"partial"\|"rejected"\|"withdrawn", tag?, user_confirmed: true }` → `{ saved, verdict, revision }`. Updates `horizon_grade` fact and records `measure.verdict`, optional `measure.tag`, and `addon.verdict` audit events. |
| `ui.slot.update` | Add-on → Host | `ui.slots` | `{ slot_id, board_id?, task_id?, descriptor: object \| null }` → `{ updated, cleared, dispatched }`. `descriptor: null` clears a slot. Host enriches dispatched event with declared `mount`. |
| `ui.panel.post` | Add-on → Host | `ui.panel` | `{ panel_id, message }` (up to 200 KiB) → `{ posted, dispatched }`, delivered live to the add-on's embedded `WebviewPanel`. |
| `ui.event` | Host → Add-on | `ui.slots` / `ui.panel` | Notification: `{ source: "slot"\|"panel", panel_id?, slot_id?, event, payload }`. Includes `panel_opened` and `panel_closed` lifecycle notices. |
| `ui_dispatch` | Bus → `ui_host` | `entomatica.ui_host` | Live notification pushed to connected UI hosts (`{ method: "ui_dispatch", params: { op, addon_id, ... } }`) covering all UI actions plus `addon.status` supervisor transitions. Latest `ui.slot.update` descriptors are replayed when a UI host connects. |
| `ui.host_event` | `ui_host` → Bus | `entomatica.ui_host` | `{ addon_id, source: "panel"\|"slot", panel_id?, slot_id?, event, payload }` → `{ delivered, recipients }`. Routes user interactions from editor webviews directly to the target add-on's `ui.event` stream. |
| `control.announce_surface` | Add-on → Host | Authenticated add-on | `{ web_url: "http://127.0.0.1:<port>/..." \| null }` → `{ announced, web_url }`. Publishes or clears a local loopback browser surface URL (auto-cleared on disconnect). |
| `control.status` / `control.start_addon` / `control.stop_addon` / `control.reload_grants` | Control / `ui_host` → Bus | `entomatica.control` / `ui_host` | Live supervisor lifecycle management and status (pid, restarts, connected, lag, accepted, dropped, last_error, web_url). |

---

## 5. Payload schemas (aligned with Entomatica source structs)

### 5.1 Tier 1 — Aligned with `src/measurement/record.rs`

Every Tier-1 record wraps the payload in:
```json
{
  "task_id": "t_9f3a...",
  "event_id": "e_71c2...",
  "revision": 2,
  "root_id": "r_20b8...",
  "worker_id": "w_54d1...",
  "source": "codex:1",
  "scope": "exact",
  "calls": 1,
  "record": {}
}
```

- **`telemetry.lifecycle`**: `{ state: "queued"|"starting"|"running"|"review"|"failed"|"done", elapsed_ms: u64 }`.
- **`telemetry.shape`**: `{ family: string|null, operation: string|null, complexity: 1..5|null, difficulty: 1..5|null, ambiguity: string|null, classifier_version: string|null, role: "standalone"|"delegated"|"coordinator"|"integration", parent_id: string|null }`.
- **`telemetry.model`**: `{ run_id, provider: "codex"|"claude"|"antigravity"|"grok", requested_model, served_model: string|null, requested_effort: "none"|"minimal"|"low"|"medium"|"high"|"xhigh"|"max"|"ultra"|"persistent"|null, served_effort: string|null, permission_class }`.
- **`telemetry.usage`**: `{ run_id, prompt_id, turn_id, call_id, input, cache_read, cache_write, output, reasoning, reasoning_ms, elapsed_ms, tool_wait_ms }` where every metric is `{ value: u64|null, unit: "tokens"|"ms", method: "reported"|"derived"|"estimated"|"unknown", missing_reason: string|null }`.
  - Accounting contract: **`input` includes `cache_read` and `cache_write`; `output` includes `reasoning`; `fresh = input - cache_read + output`.** Zero requires positive evidence; missing is `null` with `missing_reason`.
- **`telemetry.outcome`**: `{ verdict: "unreviewed"|"pass"|"pass_after_rework"|"partial"|"rejected"|"withdrawn", check_pass_count, check_fail_count, correction_count, interruption_class: "none"|"user"|"capacity"|"error", evidence_kind: "none"|"check"|"user" }`.
- **Host meta-records inside `telemetry.usage` / `telemetry.outcome` streams:** `kind: "coverage"|"gap"|"version"` supplying independent consented-start denominators, lost-interval ranges, and adapter versions.

### 5.2 Tier 2 — Aligned with `src/board.rs`, `src/procs.rs`, `src/agents.rs`, `src/activity.rs`

- **`board.tasks`** (`TaskView`):
  Includes core card fields (`id`, `board_id`, `title`, `state`, `group`, `running_via`, `attempt`, `parent`, `needs`, `provider`, `model`, `effort`, `place`, `attention`, `line`, `said`, `pid`, `held`, `open_todos`, `unread`, `ready`, `session`, `cwd_label`, `worktree`, `branch`, `flag`, `created`, `began`, `updated`, `turned`, `grade`, `has_checks`, `checks`, `goal_mode`, `swarm_mode`, `swarm`, `wait_why`, `wait_tool`, `context_tokens`, `context_limit`, `context_percent`).
  ```json
  {
    "board_id": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4",
    "id": 109,
    "title": "Rewrite add-on system specs",
    "state": "running",
    "group": "running",
    "running_via": null,
    "attempt": 1,
    "parent": null,
    "needs": [101],
    "provider": "claude",
    "model": "opus",
    "effort": "high",
    "place": "panel",
    "attention": "working",
    "line": "Editing docs/addons/v2/schemas.md",
    "said": null,
    "pid": 18200,
    "held": false,
    "open_todos": 2,
    "unread": 0,
    "ready": true,
    "session": "sess-109",
    "cwd_label": "entomatica",
    "worktree": ".entomatica/worktrees/109",
    "branch": "entomatica/109",
    "flag": "",
    "created": 1766820000,
    "began": 1766820010,
    "updated": 1766820420,
    "turned": null,
    "grade": "",
    "has_checks": true,
    "checks": "pass",
    "goal_mode": false,
    "swarm_mode": false,
    "wait_why": null,
    "wait_tool": null,
    "context_tokens": 42000,
    "context_limit": 200000,
    "context_percent": 21
  }
  ```
- **`board.processes`** (`ProcEvent`, 1:1 with `src/procs.rs` `Proc`):
  ```json
  {
    "task_id": 109,
    "attempt": 1,
    "watched": true,
    "shared": false,
    "id": "24712-1766820012345",
    "parent": "18200-1766820010000",
    "pid": 24712,
    "program": "cargo",
    "kind": "test",
    "doing": "Runs tests: cargo test --lib",
    "command": "cargo test --lib",
    "state": "running",
    "started": 1766820012345,
    "ended": null,
    "exit": null
  }
  ```
  `kind` values (exact match with `src/procs.rs`): `asks`, `provider`, `test`, `build`, `server`, `git`, `install`, `mcp`, `browser`, `search`, `script`, `shell`, `session`, `other`.
- **`board.activity`** (`ActivityEvent`, 5 live variants — every variant carries `type`, `board_id`, `task_id`):
  - Variant `"agent"`: `{ type: "agent", board_id, task_id, id, parent, provider, role, title, model, effort, state: "running"|"quiet"|"completed"|"failed"|"interrupted", doing, steps, started, updated, ended, cli, depth, swarm_phase?, swarm_role?, swarm_task?, wake_mode? }` (covers main task agent, subagents, CLI runs, and swarm members).
  - Variant `"call"`: `{ type: "call", board_id, task_id, agent_id?, call_id, tool, class: "file"|"shell"|"search"|"mcp"|"tool", mcp_server?, mcp_tool?, state: "start"|"end", ok, error?, duration_ms?, by_subagent?, turn?, at }`.
  - Variant `"resource"`: `{ type: "resource", board_id, task_id, agent_id?, call_id?, kind: "file"|"dir"|"url"|"search"|"mcp-resource"|"instruction", op: "read"|"write"|"search"|"call"|"unknown", path?, url?, outside: bool, server?, at }` (attributed by `src/addons/shell_paths.rs` across native file tools, shell commands, MCP calls, and loaded instruction files).
  - Variant `"clash"`: `{ type: "clash", board_id, task_id, other_task_id?, path, kind: "git"|"live_write", at }` (combining zero-touch `conflicts::radar()` git conflicts and concurrent live multi-task writes).
  - Variant `"context"`: `{ type: "context", board_id, task_id, agent_id, used_tokens, limit_tokens, percent, cue: "normal"|"warm"|"hot", handoff_suggested, wait_why?, wait_tool?, model?, effort? }`.

---

## 6. UI slots and embedded panel contract

### Declarative `ui.slots` (zero raw HTML injection)

The VS Code board renders slots strictly from validated JSON descriptors:

```json
{
  "kind": "pill",
  "text": "3D · 2 idle",
  "badge": 2,
  "tone": "neutral",
  "tooltip": "2 idle parent tasks · 1 file clash",
  "action": { "type": "open_panel", "panel_id": "monitor" }
}
```

Allowed descriptor kinds:
- `pill` (for `bar.pill`) — concise label, optional numeric badge, semantic tone (`neutral|ok|warn|error`), tooltip, click action (`open_panel` or `emit_event`).
- `badge` (for `card.badge`) — short chip (`<= 24` chars), semantic tone, tooltip.
- `advisor` (for `composer.advisor`) — status (`recommend|retain|clarify|deterministic|abstain`), headline, compact key/value rows (`<= 8`), optional action buttons (`accept_suggestion`, `dismiss`, `open_panel`).
- `button` (for `composer.action`) — label, tooltip, event emitted to add-on.
- `section` (for `settings.section`) — structured rows of `toggle | select | number | action` bound to `ui.event`.

Every mounted slot is automatically registered in `parts.json` as `addon.<addon-id>.<slot-id>`, giving it a visibility toggle in **Settings** and **Theme Editor** automatically.

### Embedded `ui.panel`

- Rendered in a dedicated VS Code `WebviewPanel` (`floating` via `moveEditorToNewWindow` with graceful fallback to active tab, `tab`, or `sidebar`), deduplicated per `(addon_id, panel_id)` so re-opening reveals the existing panel.
- Loads static assets from the installed OR path-linked add-on directory (`ui/`, `media/`, `lib/`) via `webview.asWebviewUri(...)`, rewriting relative `<script src>`, `<link href>`, and `<img src>` references automatically.
- Enforced Content Security Policy: `default-src 'none'; script-src 'nonce-${nonce}' ${cspSource}; style-src 'nonce-${nonce}' ${cspSource} 'unsafe-inline'; img-src ${cspSource} data: blob:; font-src ${cspSource} data:; connect-src 'none';`.
- Entomatica injects `window.entomaticaAddon = Object.freeze({ post, emit, onMessage, addonId, panelId, theme })` synchronously in `<head>` before any add-on script executes, sets active `--ea-*` theme CSS variables (`--ea-bg`, `--ea-surface`, `--ea-fg`, `--ea-muted`, `--ea-border`, `--ea-accent`, `--ea-ok`, `--ea-warn`, `--ea-err`, `--ea-kind`), and updates them live when the user switches VS Code themes or Entomatica looks.
- Panel lifecycle notices (`panel_opened`, `panel_closed`) and user events (`post(event, payload)` / `emit(msg)`) flow through `ui.host_event` → `ui.event` to the add-on backend (up to 4 MiB panel-to-host events, prototype-pollution keys blocked, structured strings including `<...>` code/diff text allowed). No VS Code APIs, filesystem APIs, or shell commands are exposed to webview scripts.

---

## 7. Verified-Rust core and proof obligations

Per `~/.agents/skills/rust-verified-dev/SKILL.md`, `src/addons/` separates a pure, zero-I/O core from the imperative IPC/SQLite/process shell:

| Module | Layer | Proof tier & property |
|---|---|---|
| `manifest.rs` | Pure core | **Kani:** bounded parsing, path-traversal/reserved-name rejection, duplicate-capability rejection, panel/slot requirement consistency. |
| `grants.rs` | Pure core | **Kani:** monotonicity & fail-closed authorization (dropping any required predicate, mismatched `grant_epoch`, or ungranted topic/board denies access). **Verus (`state_machine!`):** unbounded epoch-bump revocation invalidates every active stream, cursor, and in-flight delivery in 1 atomic step. |
| `codec.rs` | Pure core | **Kani:** frame-length ceiling (`<= 262_144`), nesting-depth ceiling (`<= 24`), duplicate-key rejection, `u64` counter bound (`<= (1<<53)-1`), zero panics on arbitrary byte slices. |
| `projection.rs` | Pure core | **Kani:** Tier-1 projection isolation proof (no Tier-2 `board.*` field can ever appear in a `telemetry.*` output variant); checked elapsed/counter arithmetic. |
| `router.rs` | Pure core | **Kani:** monotonic `ack` watermark (`ack_seq <= sent_seq`), bounded ring capacity (`<= 1_024`), single-use page-token discipline. **Verus:** multi-subscriber queue conservation (`delivered + pending + dropped == emitted`) with zero cross-subscriber interference. |
| `registry.rs`, `bus.rs`, `supervisor.rs`, `actions.rs`, `inspect.rs` | Imperative shell | Contract & integration tests with disposable temp dirs, fake companion processes, and synthetic boards. |

All workspace CI gates apply: `cargo clippy -- -D warnings`, `cargo kani -Z function-contracts`, `cargo verus verify`, anti-cheat grep gate (zero `admit(`, `assume(false`, unreviewed `external_body`), `cargo deny`/`audit`/`vet`, and `cargo nextest` on remote CI (no local build-and-install).
