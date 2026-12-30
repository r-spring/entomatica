# Building Entomatica Add-ons (v2 SDK Guide)

This guide covers building native add-ons on top of Entomatica's Add-on System v2 motherboard—whether a real-time 3D spatial monitor, a focus/flow companion, an analytics/model advisor, or a multi-agent arena.

For full protocol details see [README.md](README.md) and [schemas.md](schemas.md).

---

## 1. Bundle Layout & `manifest.json`

A cross-platform Node.js hybrid add-on needs zero separate VS Code extension and zero duplicate provider hooks or collectors:

```text
my-addon/
├── manifest.json     # Protocol v2 manifest (schema: 2)
├── addon.js          # Managed backend process connecting to Entomatica Bus v2
├── lib/              # Pure JS modules (bus client, state adapter, optional web server)
├── ui/
│   └── page.html     # Embedded panel entry (loaded inside Entomatica WebviewPanel)
└── media/            # Static JS/CSS/icons referenced relative to ui/page.html (../media/...)
```

Minimal `manifest.json`:

```json
{
  "schema": 2,
  "id": "example.spatial-monitor",
  "name": "Spatial Monitor",
  "version": "1.0.0",
  "description": "Real-time 3D activity monitor powered by Entomatica.",
  "publisher": { "name": "Example Publisher", "ed25519": null },
  "mode": "hybrid",
  "entry": { "node": "addon.js" },
  "requires": [
    "board.tasks",
    "board.processes",
    "board.activity",
    "board.multi",
    "inspect.ondemand",
    "action.focus",
    "ui.slots",
    "ui.panel"
  ],
  "optional": ["telemetry.usage"],
  "ui": {
    "panels": [
      {
        "id": "monitor",
        "title": "Spatial Monitor",
        "entry": "ui/page.html",
        "placements": ["floating", "tab", "sidebar"],
        "default_placement": "floating"
      }
    ],
    "slots": [
      { "id": "status-pill", "mount": "bar.pill" },
      { "id": "clash-badge", "mount": "card.badge" }
    ]
  },
  "storage": {
    "requested": true,
    "retention_options": ["volatile", "7d", "30d", "keep"],
    "default_retention": "30d"
  }
}
```

---

## 2. Local Development Workflow

Link a local checkout directly (no bundle copy required during iteration):

```bash
entomatica addons link /path/to/my-addon
entomatica addons enable example.spatial-monitor \
  --grant board.tasks --grant board.processes --grant board.activity \
  --grant board.multi --grant inspect.ondemand --grant action.focus \
  --grant ui.slots --grant ui.panel \
  --all-boards --auto-start
entomatica addons start example.spatial-monitor
entomatica addons status example.spatial-monitor
```

When `addons start` runs, Entomatica ensures the `entomatica addons bus` daemon is running and launches your entrypoint with:
- `ENTOMATICA_ADDON_BUS` — path to `bus.json` (`{ v: 2, endpoint, pid, token }`)
- `ENTOMATICA_ADDON_ID` — your manifest `id`
- `ENTOMATICA_ADDON_DATA_DIR` — private per-add-on data directory (`~/.entomatica/addons/data/<id>/`)
- `ENTOMATICA_ADDON_DIR` — resolved root directory of the linked or installed bundle

---

## 3. Connecting to the Add-on Bus (NDJSON over Local IPC)

1. Read `bus.json` from `process.env.ENTOMATICA_ADDON_BUS` (fallback `~/.entomatica/addons/bus.json`).
2. Connect with `net.createConnection(info.endpoint)` (Unix domain socket on Linux, named pipe `\\.\pipe\...` on Windows).
3. Send newline-delimited UTF-8 JSON frames (`<= 256 KiB` each; finite numbers, no duplicate keys):
   - **Authenticate:** `hello` with `{ protocol: 2, token, addon_id, version, mode, nonce }`.
   - **Discover boards:** `boards.list` (returns all trusted boards when `board.multi` is granted).
   - **Cut-consistent sync:** Call `snapshot` with `{ board_id: "*", topic }` (paginating via `next` until `null`), then immediately call `subscribe` with `{ board_id: "*", topics: [...], cursor: cut_cursor }` so buffered mutations since the cut are replayed cleanly with zero missed events.
   - **Acknowledge progress:** Call `ack` with `{ stream, seq }` periodically so backpressure watermarks stay clear.
   - **Handle lifecycle notices:**
     - `grants.changed`: drop any revoked view immediately and re-subscribe for remaining granted topics.
     - `gap`: trigger a fresh `snapshot` on the affected topic.
     - `shutdown`: flush state to `ENTOMATICA_ADDON_DATA_DIR` and exit cleanly within 2 seconds.

---

## 4. Consuming Live Activity, Deep Inspection & Actions

### Live streams (`board.tasks`, `board.processes`, `board.activity`)
- `board.tasks` delivers enriched task cards (`state`, `group`, `running_via`, `provider`, `model`, `effort`, `attention`, `line`, `said`, `pid`, `held`, `open_todos`, `context_tokens`, `context_limit`, `context_percent`, `swarm`).
- `board.activity` delivers 5 real-time variants (`agent`, `call`, `resource`, `clash`, `context`)—including static shell-command and MCP resource attribution (`src/addons/shell_paths.rs`) and zero-touch `git merge-tree` + live-write clash detection.

### On-demand inspection (`inspect.ondemand`)
Never poll inspection RPCs in the background; call them only on explicit user clicks:
- `inspect.conversation`: pass `direction: "backward"` for newest-first pagination (`more`, `next`) plus `thoughts[]`, `recorded_thoughts`, and `unrecorded_thoughts`. Omit `agent_id` for the main task session or pass a subagent ID.
- `inspect.terminal`: returns live held PTY screen (`source: "pty"`) plus redacted transcript shell `commands[]` pairs.
- `inspect.tool`: searches both main session and subagents for `call_id`, returning redacted input/output and `structured_patch`.
- `inspect.file_diff`: returns unified diff covering committed branch changes, staged edits, unstaged edits, and untracked files.
- `inspect.file_history`: returns newest-first individual edits (including shell-command writes) across a task and its subagents, or across the whole board.
- `inspect.activity_replay`: reconstructs chronological `board.activity` records for ended or live tasks (ideal for Replay views and post-run reviews).

### User-initiated actions (`action.focus`, `ui.slots`, `ui.panel`)
- `focus.session` / `focus.file` (with optional `line`, `column`, `mode: "diff"`, `outside_worktree: true`) / `open.url` dispatch live to connected `entomatica.ui_host` clients.
- `ui.slot.update` pushes declarative badges/pills into Entomatica's top bar and task cards (pass `descriptor: null` to clear a badge when a condition resolves).
- `ui.panel.post` pushes live JSON messages (up to `200 KiB`) into open embedded webview panels.

---

## 5. Embedded Panel Bridge (`window.entomaticaAddon`) & Optional Browser Surface

Inside `ui/page.html`, Entomatica injects `window.entomaticaAddon` synchronously in `<head>` before any script runs:

```js
// Post an event from the panel to your backend (`ui.event` notification on the bus)
window.entomaticaAddon.emit({ v: 1, type: 'ready' });
// Or explicit event name + payload
window.entomaticaAddon.post('scope', { scope: 'all' });

// Receive messages pushed by your backend via `ui.panel.post`
const off = window.entomaticaAddon.onMessage((msg) => {
  if (msg.type === 'theme-vars') applyThemeVars(msg.vars);
});
```

- Read Entomatica's active theme via CSS custom properties (`--ea-bg`, `--ea-surface`, `--ea-fg`, `--ea-muted`, `--ea-border`, `--ea-accent`, `--ea-ok`, `--ea-warn`, `--ea-err`, `--ea-kind`) and react to `{ v: 1, type: 'theme-vars', vars }` for live theme switching.
- Listen for `panel_opened` and `panel_closed` in your backend's `ui.event` handler so you only push panel snapshots while a panel is open.
- For CLI-only or multi-monitor browser access, a `hybrid` add-on may bind a loopback-only HTTP server (`127.0.0.1:0`, random 256-bit token, strict `Host`/`Origin` validation) and register its URL with `control.announce_surface`.

---

## 6. Design Invariants (Required for All Add-ons)

1. **No hidden model calls:** Never invoke providers out of sight; any AI work happens in visible, user-approved Entomatica sessions.
2. **No silent task mutations:** Never auto-start tasks, switch a user's selected model, or mutate git branches/files without explicit user confirmation.
3. **Zero raw HTML in slots:** Board slots accept validated declarative JSON only.
4. **Private storage outside repos:** Store add-on preferences and caches strictly inside `ENTOMATICA_ADDON_DATA_DIR`, never inside user repositories.
5. **Graceful degradation:** If an optional capability (e.g., `inspect.ondemand` or `action.focus`) is not granted, show a clear permission prompt rather than failing silently.
