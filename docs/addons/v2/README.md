# Entomatica Native Add-on System v2

Status: implemented and shipped (Entomatica v0.34+).
Authority: `docs/addons/v2/` defines the native Add-on System v2 architecture (superseding v1). Wire schemas live in [schemas.md](schemas.md), the developer guide lives in [addon-sdk.md](addon-sdk.md), and the phased delivery blueprint lives in [migration.md](migration.md).

Entomatica v2 acts as a shared real-time motherboard for first-party and user-trusted add-ons—including **Ento-zon** (measurement validation, model selection, and plan optimization), **Spatial Monitor** (real-time 3D activity and process monitor), focus/flow overlays, and multi-agent arenas—as **native companions** built directly on Entomatica's Rust engine with explicit capability consent, zero idle overhead, and full user control.

---

## 1. Why v2 replaces v1

Protocol 1 was designed for an untrusted, single-purpose, sandboxed counter. Every core requirement of Ento-zon and Spatial Monitor conflicts with v1:

| Area | v1 (protocol 1) | v2 (native companions) |
|---|---|---|
| Runtime & OS | Linux x86-64 static ELF only; Windows disabled | Native Windows x64 / Linux x64 / Linux arm64 binaries, cross-platform Node.js (`entry.node`), or companion clients |
| Sandbox & limits | Namespaces + Landlock ABI 3 + seccomp, 128 MiB, 30 s CPU, no disk | No OS sandbox; normal user process under explicit per-capability grants |
| Persistence | Session-only, zero disk writes | Dedicated private folder `~/.entomatica/addons/data/<addon-id>/` outside repos |
| Approval | Re-type `START WITH LOG` in foreground terminal every launch | Persistent per-capability grant saved outside repos; re-prompts only on expansion or key change |
| Concurrency | One owner lock per board; single active add-on | One per-user Add-on Bus; multiple concurrent add-ons across multiple trusted boards |
| Data scopes | `task.lifecycle` only (other 4 topics return no data) | 16 granular opt-in capabilities across 4 tiers (`telemetry.*`, `board.*`, `action.*`, `ui.*`) |
| Deletes & gaps | Delete invalidates entire stream (no tombstones) | Explicit `op: "upsert" | "delete"` tombstones, contiguous seq watermarks, and `gap` notices |
| Return channel | One-way host → add-on; zero actions or UI | Bidirectional RPCs: focus session/file, advise, propose plan, record verdict, UI slots & panels |
| UI integration | Settings → Add-ons status buttons only | Both embedded `ui.panel` + declarative `ui.slots` AND standalone companion apps/extensions |
| Board capture | Temporary SQLite triggers (`entomatica_lifecycle_*`, 256 rows) | In-process host event broadcast + existing `follow`/`procs`/`agents`/`measurement` readers |

---

## 2. System topology

One standalone Rust `entomatica` engine owns the **Add-on Bus**. VS Code, CLI commands, managed add-on bundles, and standalone companion apps all speak to the same engine over the same local IPC contract. No VS Code extension is required to run the bus headless.

```text
+-------------------------------------------------------------------------+
|                    User's machine (Windows / Linux)                     |
|                                                                         |
|   +-----------------------------+      +----------------------------+   |
|   |  Entomatica Rust Engine     |      |  ~/.entomatica/addons/     |   |
|   |  - Trusted boards registry  |<---->|   bus.json (0600 / SID)    |   |
|   |  - Add-on Bus (IPC server)  |      |   registry.json            |   |
|   |  - Typed projections (v2)   |      |   grants/<id>.json         |   |
|   |  - Supervisor (bundles)     |      |   installed/<id>/<ver>/    |   |
|   |  - Action gate & UI router  |      |   data/<id>/  (private)    |   |
|   +----+----------+-------------+      +----------------------------+   |
|        |          |                                                     |
|        | Named pipe (Windows, user-SID DACL)                            |
|        | Unix socket (Linux, mode 0600)                                 |
|        | [or --stdio for standalone/test harnesses]                     |
|        |                                                                |
|        +----------------------------+----------------------------+      |
|        |                            |                            |      |
|        v                            v                            v      |
|  +-----------+              +---------------+            +------------+ |
|  | Managed   |              | Companion app |            | VS Code    | |
|  | bundle    |              | or separate   |            | host       | |
|  | (e.g.     |              | extension     |            | - Settings | |
|  | ento.zon) |              | (e.g. Spatial |            | - ui.slots | |
|  |           |              | Monitor)      |            | - ui.panel | |
|  +-----------+              +---------------+            +------------+ |
+-------------------------------------------------------------------------+
```

### Runtime layout under `~/.entomatica/addons/`

All runtime state lives outside every project repository (respecting `ENTOMATICA_HOME` when set, per `src/home.rs`):

| Path | Owner | Purpose |
|---|---|---|
| `bus.json` | Engine (bus owner) | `{ "v": 2, "endpoint": "...", "pid": 1234, "token": "<64-hex>" }`. Protected `0600` on Linux and current-user-SID DACL on Windows (reusing `src/wire.rs` ACL helpers). Replaced atomically when a new bus starts; removed on clean shutdown. |
| `registry.json` | Engine | Installed managed bundles, registered companion IDs, enabled state, auto-start flag, pinned publisher key/digest, and version history. |
| `grants/<addon-id>.json` | Engine | User-approved capabilities, `grant_epoch`, allowed board scope (`"*"` or explicit board IDs), retention choice, approval timestamp, and manifest digest. |
| `installed/<addon-id>/<version>/` | Engine | Copied immutable bytes of managed bundles (`manifest.json`, platform binary, optional `ui/` assets, optional `package.json` signature envelope). |
| `data/<addon-id>/` | Add-on (private) | Add-on's own persistent storage (SQLite, append-only logs, caches, exports). Never shared across add-ons; never placed inside any project repo. Cleared only by **Delete add-on data**. |

### Multi-board index

Trusted boards are indexed from `~/.entomatica/boards/` (`src/home.rs` trust markers). A board becomes visible on the bus only if it is trusted on this machine. Add-ons with a single-board grant receive events only for their bound board IDs; add-ons granted `board.multi` receive `boards.list` updates and may subscribe with `"board_id": "*"`.

---

## 3. Packaging and connection modes

Every add-on declares a `mode` in `manifest.json`:

1. **`bundle` (managed by Entomatica):** Contains `manifest.json`, optional platform-native executable(s) (`windows-x64`, `linux-x64`, `linux-arm64`) or a cross-platform Node.js entrypoint (`entry.node`), and optional static `ui/` assets for embedded panels. Installed explicitly via `entomatica addons install <dir>` (immutable copy), linked during local development via `entomatica addons link <dir>` (path-linked without copying), or installed from **Settings → Add-ons → Install…**. Entomatica verifies SHA-256 checksums across installed bundle files and checks the Ed25519 publisher signature when provided (or warns clearly and pins the SHA-256 digest for unsigned local dev builds). The long-lived `entomatica addons bus` daemon supervises managed processes with clean `shutdown`, bounded crash-recovery backoff (max 3 restarts in 60 s, then `faulted`), stderr log capture, and environment variables `ENTOMATICA_ADDON_BUS`, `ENTOMATICA_ADDON_ID`, `ENTOMATICA_ADDON_DATA_DIR`, and `ENTOMATICA_ADDON_DIR`.
2. **`companion` (externally launched):** A standalone CLI daemon, desktop app, or separate editor extension that connects directly to the endpoint in `~/.entomatica/addons/bus.json` using its token, `addon_id`, and pre-registered manifest. No duplicate provider hooks or collector processes are needed when consuming Entomatica's streams.
3. **`hybrid`:** Ships as a managed bundle for embedded use inside Entomatica (`ui.panel` + `ui.slots`) while optionally announcing a local loopback web surface via `control.announce_surface` for browser or CLI-only use against the same IPC bus. Spatial Monitor and Ento-zon both use `hybrid`.

---

## 4. Lifecycle and consent model

No add-on is auto-discovered from a project repository, installed silently, or started before explicit user approval.

```text
  [install / register]
          |
          v
      installed  (disabled by default; zero access, zero background work)
          |
          | user reviews capabilities by tier & clicks Enable
          v
       enabled   (grant saved with grant_epoch = N; optional "Start with board")
          |
          | user clicks Start (or "Start with board" fires)
          v
     connecting  ---> hello handshake ---> active <---> paused
          |                                   |            |
          +---- crash / protocol error ----> faulted       | Stop
          |                                   |            v
          +---- user clicks Revoke --------> revoked    stopped
```

### Approval rules

- **Initial enable:** Show publisher identity (signed key fingerprint or explicit `unsigned local package` badge), exact capabilities grouped by Tier 1–4 with plain-English descriptions and sample fields, board scope (single board vs all trusted boards), storage location (`~/.entomatica/addons/data/<addon-id>/`), and optional auto-start toggle.
- **Capability expansion or publisher key change:** Immediately invalidates prior approval, bumps `grant_epoch`, stops delivery if active, and requires fresh user confirmation before re-enabling.
- **Patch/minor update with identical capabilities and same signer:** Preserves `enabled`, `auto_start`, and `board_scope` automatically when `requires_reapproval` is `false`.
- **Default board scope on enable:** Passing `--board <id>` binds a single board; omitting `--board` defaults cleanly to all trusted boards (`--all-boards`) when permitted so newly enabled add-ons are immediately usable without silent empty-scope denials.
- **Optional capabilities default OFF.** For an add-on from the list in Settings, the ones it needs to show anything (`ui.panel`, `ui.slots`) are ticked at first, and the question before it is turned on names them. A user may enable a subset of optional capabilities without granting the rest. Denying a `requires` capability blocks enabling with a clear explanation.

### Separate user controls (CLI and Settings → Add-ons)

Every action is explicit and independently available:

- **Enable / Disable** — grant or temporarily suspend execution without deleting saved data.
- **Start / Stop** — launch or gracefully stop a running session (`shutdown` RPC, 2 s grace, then terminate).
- **Permissions** — inspect and toggle optional capabilities, board scope, and auto-start.
- **Revoke** — immediately bump `grant_epoch`, push `grants.changed`, drain/close active streams, invalidate all cursors, terminate managed processes, and set state to `revoked`.
- **Delete add-on data** — remove `~/.entomatica/addons/data/<addon-id>/` (stopped/revoked first; warns that user-exported files outside this folder are not removed).
- **Uninstall** — stop, revoke, remove `~/.entomatica/addons/installed/<addon-id>/` and registry entry; asks separately whether to keep or delete `data/<addon-id>/`.

---

## 5. Zero-overhead and resilience guarantees

1. **Zero idle cost:** If no connected add-on has an active subscription for a topic, the engine does no extra serialization, polling, or projection work. Process trees (`src/procs.rs`) and agent trees (`src/agents.rs`) are read only when at least one subscriber asks for `board.processes` or `board.activity`.
2. **Non-blocking backpressure:** Modeled on `src/follow.rs` `Feed`. Each subscriber gets:
   - An ordered queue capped at **1,024 frames** or **32 MiB** (whichever hits first).
   - Latest-wins coalescing for replaceable snapshot keys (for example, `board.tasks` status updates when a consumer falls behind on high-frequency churn).
   - On ordered overflow, the host drops the stalled stream's pending events, increments `dropped`, sends a `gap` notification, and keeps every other subscriber and the board itself completely unaffected.
3. **Zero SQLite triggers:** Unlike v1's `entomatica_lifecycle_*` triggers in `src/addons/journal.rs`, v2 broadcasts mutations in-process inside the engine (plus lightweight revision checks for cross-process CLI writers). Board databases carry zero add-on schema artifacts and need zero crash cleanup or `purge` repairs.
4. **Full isolation of failure:** A crashing, hanging, malformed, or uninstalled add-on never blocks task execution, Finish, merges, or VS Code rendering.

---

## 6. Privacy and security boundary

Even without an OS sandbox, Entomatica strictly enforces the boundary between what an add-on is *allowed to receive from Entomatica* and what stays inside the engine:

1. **Typed per-tier projections:** A Tier-1-only add-on (`telemetry.*`) NEVER receives Tier-2 fields (titles, raw prompts, file paths, command lines, worktree branches, account names, or transcript text). Projections are built by dedicated typed Rust constructors—never by redacting a serialized `Task`. This property is proved with Kani harnesses (see [schemas.md](schemas.md#6-verified-rust-core-and-proof-obligations)).
2. **Explicit CLI/host control plane:** Add-on capability grants, scopes, and lifecycle changes are performed through explicit `entomatica addons install|link|enable|disable|grants|revoke|purge-data|uninstall` CLI commands (which can be invoked directly without an `ENTOMATICA_TASK` block) or Settings → Add-ons dialogs; add-ons themselves can never self-grant capabilities or alter scopes over the Add-on Bus IPC protocol.
3. **Pull-only deep inspection:** `inspect.ondemand` never streams conversation text, terminal output, or diffs continuously. Every fetch is explicit, paginated/line-bounded, and passes command/secret redaction through `vault::redact_display`.
4. **No silent host mutations:** `action.advise` produces read-only display advice. `action.propose_plan` loads a draft into Entomatica's Plan Review UI and never queues or starts tasks without user confirmation. `action.focus` brings an existing session or file into view and never resumes a stopped task. `action.record_verdict` writes an explicitly user-confirmed verdict or tag.
5. **No hidden model calls:** Neither Entomatica nor the Add-on Bus initiates provider calls on behalf of an add-on. Any model-assisted workflow must open a visible user-approved session.
6. **Local-only IPC auth:** The bus binds exclusively to a per-user local pipe/socket with restrictive OS ACLs (`0600` on Linux, current-user-SID DACL on Windows) and requires the 256-bit hex token from `bus.json` in `hello`, compared in constant time (`wire::ct_eq`).

---

## 7. Relationship to v1 documentation and other specs

- **Supersedes (on implementation):** `docs/addons.md`, `docs/addons/v1/`, and `docs/spatial-monitor/` (v1 Rattle-based design draft).
- **Compatibility:** Protocol v1 and v2 are distinct major versions. v2 hosts reject `protocol: 1` frames with `unsupported_version` and never silently downgrade to weaker rules.
- **Consumer specs:** Built to pair directly with Ento-zon (`specs/v2-native-addon.md` in the Ento-zon repository) and the companion 3D Spatial Monitor (`docs/spec-entomatica-native-addon.md` in the monitor repository).
- **Long Horizon naming:** Existing `src/horizon.rs`, `vendor/longhorizen`, and `clients/vscode/media/board/horizon.js` stay in place until Ento-zon reaches parity and passes its evidence gates (see [migration.md](migration.md#5-phase-5-long-horizon-retirement)).
