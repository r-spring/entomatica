# Entomatica add-ons

Entomatica Add-on System v2 replaces the sandboxed protocol 1 counter host with a
native, per-user Add-on Bus for trusted extensions such as **Ento-zon** and
**Spatial Monitor**. Protocol 1 (Linux namespaces/Landlock/seccomp, SQLite
trigger journals, and `START WITH LOG` foreground sessions) is retired.

Full specifications live in:

- [docs/addons/v2/README.md](addons/v2/README.md) — architecture, runtime layout, lifecycle, and consent model
- [docs/addons/v2/schemas.md](addons/v2/schemas.md) — `manifest.json` v2 schema, 16 capabilities, wire frames, and verification
- [docs/addons/v2/migration.md](addons/v2/migration.md) — code rewrite and migration blueprint

## Runtime layout

All add-on state is stored outside project repositories under
`~/.entomatica/addons/` (or `$ENTOMATICA_HOME/addons/` when set):

- `bus.json` — active local IPC endpoint and auth token (`0600` on Linux, user-SID DACL on Windows)
- `registry.json` — installed add-ons, enabled state, auto-start flag, and pinned digest/key
- `grants/<id>.json` — saved per-capability grants, `grant_epoch`, board scope, and retention
- `installed/<id>/<version>/` — verified immutable bundle files
- `data/<id>/` — private persistent storage for that add-on

No add-on is auto-discovered, enabled, or started without explicit user approval.

## CLI commands

All commands use the `entomatica addons` prefix. Mutating and inspection-state
commands are user-only and cannot be invoked from inside an agent session.

| Command | Purpose |
|---|---|
| `describe` | Print supported protocol version, capability tiers, and bus limits. |
| `inspect` | Read and validate a v2 `manifest.json` from stdin without installing or granting anything. |
| `list` | List installed add-ons and their current state. |
| `install <DIR>` | Verify and copy a bundle directory into `installed/` (disabled by default; warns if unsigned). |
| `enable <ID> [--grant CAP]... [--all-boards \| --board BOARD_ID] [--auto-start] [--keep RETENTION]` | Save an explicit grant covering required capabilities and selected optional capabilities. |
| `disable <ID>` | Suspend an add-on without removing its saved data. |
| `start <ID>` | Launch a supervised `bundle` or `hybrid` add-on process. |
| `stop <ID>` | Gracefully stop a running add-on process. |
| `grants [ID]` | Inspect saved grants for one add-on or all add-ons. |
| `status [ID]` | Inspect runtime status, active state, lag, and dropped counts. |
| `revoke <ID>` | Bump `grant_epoch`, clear granted capabilities, stop active delivery, and set state to `revoked`. |
| `purge-data <ID>` | Delete private files under `~/.entomatica/addons/data/<id>/`. |
| `uninstall <ID> [--delete-data]` | Stop, revoke, and remove the installed bundle; optionally delete `data/<id>/`. |
| `bus` | Run the per-user Add-on Bus v2 IPC server in the foreground until Ctrl+C or shutdown. |

## Capability tiers

Optional capabilities default off. Expanding capabilities or changing a
publisher key invalidates the prior grant and requires fresh user approval.

| Tier | Name | Capabilities |
|---|---|---|
| 1 | Sanitized telemetry | `telemetry.lifecycle`, `telemetry.shape`, `telemetry.model`, `telemetry.usage`, `telemetry.outcome` |
| 2 | Rich local workspace | `board.tasks`, `board.processes`, `board.activity`, `board.multi`, `inspect.ondemand` |
| 3 | Gated host actions | `action.focus`, `action.advise`, `action.propose_plan`, `action.record_verdict` |
| 4 | UI extension points | `ui.slots`, `ui.panel` |

Tier-1-only grants receive typed opaque-ID projections and never receive Tier-2
fields such as titles, prompts, paths, commands, branches, or account labels.
See [docs/addons/v2/schemas.md](addons/v2/schemas.md) for exact field schemas and
guardrails.

## Settings → Add-ons

In VS Code, **Settings → Add-ons** provides the same controls for listing,
installing, enabling by capability tier, starting, stopping, opening declared
`ui.panel` views, revoking, deleting private data, and uninstalling.
