# Entomatica Add-on System v2 — Code Rewrite & Migration Blueprint

Companion to [README.md](README.md) and [schemas.md](schemas.md). Maps every existing v1 file to its v2 replacement and sequences the implementation across five clean phases.

---

## 1. Disposition of existing v1 code

### Delete (sandbox & trigger machinery retired)

| Path | Reason |
|---|---|
| `src/addons/linux.rs` | Linux namespace / Landlock / seccomp launcher dropped in v2 |
| `src/addons/windows.rs` | Windows AppContainer / Job Object launcher dropped in v2 |
| `src/addons/windows/network.rs` | Windows Filtering Platform blocker dropped in v2 |
| `src/addons/journal.rs` | SQLite trigger journal (`entomatica_lifecycle_*`) replaced by in-process broadcast |
| `src/addons/counter_test.rs` | Replaced by v2 Bus integration test suite |
| `docs/spatial-monitor/` | Superseded by native companion spec in the monitor repository |
| `docs/addons/v1/` & `tests/addons/linux/` | Archive/remove once v2 tests land and v1 CLI verbs are retired |

### Rewrite / replace in `src/addons/`

| New file | Layer | Responsibility |
|---|---|---|
| `src/addons/mod.rs` | Facade | Public entry points, protocol version constant (`PROTOCOL = 2`), capability enum & registry |
| `src/addons/manifest.rs` | Pure core | Parse & validate `manifest.json` v2 (modes, platforms, ui panels/slots, storage options) |
| `src/addons/grants.rs` | Pure core | `#[must_use]` grant tokens, epoch checks, board-scope checks, Tier 1–4 predicates + Kani/Verus proofs |
| `src/addons/codec.rs` | Pure core | Strict 256 KiB NDJSON framing, depth 24, duplicate-key rejection, `MAX_COUNT` checks + Kani proofs |
| `src/addons/projection.rs` | Pure core | Typed constructors for Tier-1 (`telemetry.*`) and Tier-2 (`board.*`) records (never raw `Task` redaction) + Kani proofs |
| `src/addons/router.rs` | Pure core | Multi-board, multi-subscriber stream router, `1,024`-frame / `32 MiB` bounded queues, latest-wins coalescing, tombstones, `ack`/`gap` state machine + Kani/Verus proofs |
| `src/addons/registry.rs` | Shell | `~/.entomatica/addons/{registry.json,grants/,installed/,data/}` CRUD, SHA-256 + optional Ed25519 verification, safe atomic writes |
| `src/addons/bus.rs` | Shell | Per-user local IPC server (`bus.json` + Windows user-SID named pipe / Linux `0600` Unix socket via `src/wire.rs` + `--stdio` adapter), constant-time token check, heartbeat/health loop |
| `src/addons/supervisor.rs` | Shell | Lifecycle manager for `bundle`/`hybrid` executables (spawn, stdout/stderr ring buffer, graceful 2 s `shutdown`, restart backoff, revoke termination) |
| `src/addons/actions.rs` | Shell | Gated handlers for `focus.session`, `focus.file`, `advice.publish`, `plan.propose` (delegating to `plans::validate`), `verdict.record` |
| `src/addons/inspect.rs` | Shell | Bounded pull-only handlers for `inspect.conversation`, `inspect.terminal`, `inspect.tool`, `inspect.file_diff` with `vault::redact_display` |

---

## 2. Wiring into existing Entomatica modules

| Module | Change required |
|---|---|
| `src/wire.rs` | Extract shared Windows user-SID named-pipe DACL + Linux `0600` Unix socket listener helpers for `src/addons/bus.rs` to reuse without duplicating unsafe Win32 code. |
| `src/home.rs` | Add `addons_dir()`, `addons_data_dir(id)`, and `list_trusted_boards()` (reading `~/.entomatica/boards/` markers cleanly). |
| `src/board.rs` | Emit lightweight in-process change notifications (task upsert/delete + revision counter) to the bus when running inside the engine; zero SQLite triggers or new tables required. |
| `src/follow.rs` | Optionally embed or connect to the local Bus v2 server so board feeds and UI slot updates flow through the existing VS Code extension channel without extra subprocesses. |
| `src/procs.rs` | Expose `procs::Reader` subscriptions only when at least one add-on holds `board.processes` and subscribes (zero polling when unsubscribed). |
| `src/agents.rs` & `src/activity.rs` | Expose typed subagent/tool/resource/clash/context snapshots & deltas when `board.activity` is subscribed, and bounded slice queries for `inspect.ondemand`. |
| `src/measurement/` | Bridge normalized records (`Record` / `Body` in `src/measurement/record.rs`) into the Tier-1 `telemetry.*` stream when consented. Flip `delivers_to_addons` in `src/measurement/mod.rs` to reflect active grant-gated delivery. |
| `src/plans.rs` | Reuse `plans::validate` and Plan v2 types to validate incoming `plan.propose` payloads before sending them to the Plan Review UI. |
| `src/cli.rs` | Replace v1 `addons` verbs with: `addons list`, `addons describe`, `addons inspect`, `addons install <dir>`, `addons enable <id>`, `addons disable <id>`, `addons start <id>`, `addons stop <id>`, `addons grants [<id>]`, `addons status [<id>]`, `addons revoke <id>`, `addons purge-data <id>`, `addons uninstall <id>`, `addons bus` (all emit JSON by default). Keep `user_only(...)` on every mutating verb. |
| `clients/vscode/addons.js` | Rewrite into full Add-on Manager: list installed/registered add-ons, capability-tier consent dialog, enable/disable/start/stop/permissions/revoke/purge-data/uninstall controls, and `ui.panel` lifecycle host. |
| `clients/vscode/extension.js` | Route `focus.session` through the single unified show-session code path (exact panel/terminal focus + scroll to bottom); host embedded `WebviewPanel`s with strict CSP and theme CSS variable syncing; forward `ui.slots` updates and `ui.event` callbacks. |
| `clients/vscode/media/board/settings.js` & `parts.json` | Expand **Settings → Add-ons** to show all installed add-ons, per-tier capability toggles, storage usage/retention, and dynamic `addon.<id>.<slot>` part registration. |

---

## 3. Phased implementation roadmap

Each phase is self-contained and leaves Entomatica working cleanly. Heavy Rust builds and Kani/Verus checks run on remote CI (never local build-and-install).

### Phase 1 — Verified core, Bus v2, Registry & CLI (foundation)
- Delete v1 sandbox and SQLite-trigger modules (`linux.rs`, `windows.rs`, `windows/network.rs`, `journal.rs`, `counter_test.rs`).
- Build pure core (`manifest.rs`, `grants.rs`, `codec.rs`, `projection.rs`, `router.rs`) with Kani + Verus harnesses.
- Extract shared IPC ACL helper from `src/wire.rs`; build `registry.rs`, `bus.rs`, `supervisor.rs`, and new `entomatica addons ...` CLI verbs.
- **Exit gate:** Synthetic echo/test companion connects over Windows named pipe and Linux Unix socket, receives `grants.changed` on revoke, survives overflow with `gap`, and passes Kani/Verus proofs in remote CI.

### Phase 2 — Tier-1 Telemetry, Actions & Declarative Slots (unblocks Ento-zon)
- Wire `src/measurement/` normalized records into `telemetry.{lifecycle,shape,model,usage,outcome}` + `coverage`/`gap`/`version` meta-records.
- Implement `request.advise` / `advice.publish` and `request.optimize_plan` / `plan.propose` (reusing `src/plans.rs` validation) + `verdict.record`.
- Add declarative `ui.slots` rendering (`bar.pill`, `card.badge`, `composer.advisor`, `composer.action`, `settings.section`) and dynamic `parts.json` registration in `clients/vscode`.
- **Exit gate:** Ento-zon bundle installs, receives Tier-1 streams with zero Tier-2 leakage, publishes a synthetic composer advisory, and loads a validated draft plan into Plan Review without auto-starting anything.

### Phase 3 — Tier-2 Workspace, Inspection, Focus & Embedded Panel (unblocks Spatial Monitor)
- Wire `board.tasks`, `board.processes` (`src/procs.rs`), `board.activity` (`src/agents.rs` + `src/activity.rs`), and `board.multi` (`src/home.rs`).
- Implement pull-only `inspect.ondemand` handlers with `vault::redact_display`.
- Implement `focus.session` and `focus.file` wired to Entomatica's single unified show-session path.
- Implement embedded `ui.panel` host (`WebviewPanel` with strict CSP, theme CSS sync, and `postMessage` bridge).
- **Exit gate:** Spatial Monitor runs both embedded (`ui.panel`) and as a companion extension, renders live process satellites and file clashes, loads redacted diffs on click, and jumps straight to the exact card session on double-click.

### Phase 4 — Cross-OS hardening & release verification
- Full Windows x64 + Linux x64 remote CI matrix (`nextest`, `clippy`, `deny`, `audit`, `vet`, `kani`, `verus`, anti-cheat gate).
- Verify zero idle CPU overhead when no add-on subscribes to `board.processes` or `board.activity`.
- Real-editor VSCodium verification on Linux + Windows smoke test; update user docs (`docs/addons.md` pointer and `docs/reference.md`).

### Phase 5 — Long Horizon retirement (gated on Ento-zon)
Do **not** begin until Ento-zon passes its collection, validation, and selection gates and the user explicitly authorizes deprecation:
1. Migrate any retained historical summaries if explicitly requested.
2. Remove `src/horizon.rs`, `src/horizon_algo.rs`, `vendor/longhorizen`, `clients/vscode/media/board/horizon.js`, and `entomatica.experimental.longHorizon`.
3. Update `parts.json` and CLI help text; decide separately on archiving `~/.longhorizen`.

---

## 4. Compatibility & rollback

- Existing `entomatica follow`, `list`, `show`, `processes`, and `measure` commands remain untouched and independent of add-ons.
- Removing `~/.entomatica/addons/` or uninstalling any add-on immediately restores a stock Entomatica board with zero leftover database schema or hooks.
- If a v2 add-on misbehaves, **Disable** or **Revoke** stops it immediately without restarting Entomatica or any running coding-agent session.
