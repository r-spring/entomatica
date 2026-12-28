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
- `entry`: object mapping target (`"windows-x64" | "linux-x64" | "linux-arm64"`) to a relative forward-slash path inside the bundle (no `..`, no leading `/`, no symlinks/reparse points, no reserved Windows device names). May be omitted or empty for `"companion"` mode.
- `requires` / `optional`: arrays of known capability names from Section 2; no duplicates within or across lists.
- `ui.panels[]`: relative `entry` path inside `ui/`, `placement`: `"tab" | "floating" | "sidebar"`. Requires `"ui.panel"` in `requires` or `optional`.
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
| `inspect.ondemand` | Pull-only RPCs (`inspect.conversation`, `inspect.terminal`, `inspect.tool`, `inspect.file_diff`) with bounded slices and secret redaction | Continuous background transcript scraping, files outside task workspace, credential stores | Load redacted chat, terminal, tool output, or diffs only when you click. |

### Tier 3 — Gated Host Actions (bidirectional, never silent)

| Capability | Unlocked RPC(s) | Hard guardrails | Consent summary shown to user |
|---|---|---|---|
| `action.focus` | `focus.session`, `focus.file` | Focuses an existing session (panel or terminal, scrolled to bottom) or opens a file/diff. Never starts/resumes a task or touches files outside trusted roots. | Jump back to a task's session or open its files when you double-click. |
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
  - Integer counters: `0..=9_007_199_254_740_991` (`(1u64 << 53) - 1`).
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
| `boards.list` | Add-on → Host | Requires `board.multi` (otherwise returns only assigned single board). Result: `{ boards: [{ board_id, name, path_label, active, trusted, task_count }] }`. |
| `subscribe` | Add-on → Host | **Params:** `{ board_id: "<id>" | "*", topics: [...], cursor?: "<tok>" }`. Denies entire request if any topic or board scope is unauthorized. Result: `{ stream, board_id, topics[], grant_epoch }`. |
| `unsubscribe` | Add-on → Host | **Params:** `{ stream }`. Result: `{}`. |
| `snapshot` | Add-on → Host | **Params:** `{ board_id, topic, page?: "<tok>", limit?: 1..200 }`. Result: `{ records[], next: "<tok>"|null, cut_cursor, grant_epoch }`. Single consistent cut; page tokens single-use. |
| `event` | Host → Add-on | Notification: `{ stream, seq, board_id, topic, op: "upsert"|"delete", revision, grant_epoch, record }`. `seq` starts at 1 per stream. |
| `ack` | Add-on → Host | **Params:** `{ stream, seq }`. Idempotent highest contiguous processed sequence. Result: `{ cursor }`. Rejects future/foreign seq. |
| `gap` | Host → Add-on | Notification: `{ stream, topic, reason: "overflow"|"cursor_expired"|"adapter_drift"|"host_restart", lost_estimate: u64|null }`. |

### 4.3 Pull inspection (`inspect.ondemand`)

| Method | Direction | Params / Result summary |
|---|---|---|
| `inspect.conversation` | Add-on → Host | `{ board_id, task_id, agent_id?, cursor?, limit? }` → `{ entries: [{ o, i, at, kind, name, call, text, error, size? }], next, truncated }`. |
| `inspect.terminal` | Add-on → Host | `{ board_id, task_id, lines?: 1..2000 }` → `{ lines[], redacted: true, live }`. |
| `inspect.tool` | Add-on → Host | `{ board_id, task_id, call_id }` → `{ call_id, name, input_redacted, output_redacted, error, duration_ms, truncated }`. |
| `inspect.file_diff` | Add-on → Host | `{ board_id, task_id, path }` → `{ path, status: "added"|"modified"|"deleted", hunks[], truncated }`. Path validated inside task worktree/workspace. |

### 4.4 Bidirectional actions & UI callbacks

| Method | Direction | Capability | Summary |
|---|---|---|---|
| `focus.session` | Add-on → Host | `action.focus` | `{ board_id, task_id, agent_id? }` → `{ focused: bool, place, reason? }`. Uses Entomatica's single unified show-session path (panel or terminal, scrolled to bottom). |
| `focus.file` | Add-on → Host | `action.focus` | `{ board_id, task_id, path, mode?: "open"|"diff" }` → `{ opened: bool, reason? }`. |
| `request.advise` | Host → Add-on | `action.advise` | `{ request_id, board_id, draft_rev, features, available_candidates[] }`. Sent when the user edits/opens the composer or explicitly clicks Refresh Advice (never background polling). |
| `advice.publish` | Add-on → Host | `action.advise` | `{ request_id?, board_id, target: "composer" | { task_id }, decision }`. |
| `request.optimize_plan` | Host → Add-on | `action.propose_plan` | `{ request_id, board_id, draft_rev, draft_structure, constraints, available_candidates[] }`. Triggered ONLY when user clicks **Optimize Plan**. |
| `plan.propose` | Add-on → Host | `action.propose_plan` | `{ request_id, board_id, draft_rev, plan_v2, rationale_sidecar }`. Engine validates via `plans::validate` before handing to Plan Review UI. |
| `verdict.record` | Add-on → Host | `action.record_verdict` | `{ board_id, task_id, verdict, tag?, user_confirmed: true }` → `{ saved: bool, revision }`. |
| `ui.slot.update` | Add-on → Host | `ui.slots` | `{ slot_id, descriptor }` (validated declarative descriptor, see Section 5). |
| `ui.panel.post` | Add-on → Host | `ui.panel` | `{ panel_id, message }` forwarded to the add-on's embedded `WebviewPanel`. |
| `ui.event` | Host → Add-on | `ui.slots` / `ui.panel` | `{ source_type: "slot"|"panel", source_id, event, payload }`. |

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
  ```json
  {
    "id": 109,
    "title": "Rewrite add-on system specs",
    "state": "running",
    "attempt": 1,
    "parent": null,
    "needs": [101],
    "provider": "claude",
    "model": "opus",
    "effort": "high",
    "place": "panel",
    "attention": "working",
    "line": "Editing docs/addons/v2/schemas.md",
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
    "swarm_mode": false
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
- **`board.activity`** (`ActivityEvent`, 1:1 with `src/agents.rs` & `src/activity.rs`):
  - Variant `"agent"`: `{ id, parent, provider, role, title, model, effort, state: "running"|"quiet"|"completed"|"failed"|"interrupted", doing, steps, started, updated, ended, cli, depth, task_id }`.
  - Variant `"call"`: `{ task_id, agent_id, call_id, phase: "start"|"end"|"error", kind: "tool"|"mcp"|"shell", name, summary, server?, at, duration_ms? }`.
  - Variant `"resource"`: `{ task_id, agent_id, call_id, kind: "file"|"dir"|"url"|"mcp", op: "read"|"write"|"search"|"call", target, outside_workspace: bool, at }`.
  - Variant `"clash"`: `{ resource_target, task_ids: [u32], op: "write", first_at, last_at }`.
  - Variant `"context"`: `{ task_id, agent_id, used_tokens, limit_tokens, percent, cue: "normal"|"warm"|"hot" }`.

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

- Rendered in a dedicated VS Code `WebviewPanel` (tab, floating window, or sidebar view).
- Loads static assets strictly from `~/.entomatica/addons/installed/<addon-id>/<version>/ui/` via `webview.asWebviewUri(...)`.
- Enforced Content Security Policy: `default-src 'none'; img-src ${csp} data: blob:; style-src ${csp} 'unsafe-inline'; script-src 'nonce-${nonce}' ${csp}; font-src ${csp}; connect-src 'none';`.
- Entomatica injects active theme CSS custom properties (`--ea-bg`, `--ea-fg`, `--ea-accent`, `--ea-border`, `--ea-ok`, `--ea-warn`, `--ea-err`, etc.) and updates them live when the user switches themes.
- The `postMessage` bridge forwards only `{ type: "addonEvent", event, payload }` → `ui.event` and `ui.panel.post` → webview. It exposes zero VS Code APIs, filesystem APIs, or shell commands.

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
