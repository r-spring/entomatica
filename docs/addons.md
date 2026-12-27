# Entomatica add-ons

Use a local counter to preview exactly how much task data you would share.
**Only Linux x86-64 can request a hosted lifecycle session in this source revision.**
Package verification, preview and the synthetic counter work independently
of activation. No add-on starts automatically.

This page defines protocol 1. The wire reference and examples are in
`docs/addons/v1/README.md`. Publisher instructions are in
`docs/addons/v1/packages.md`. Run `entomatica addons describe` to check the
installed engine before following these instructions. Older releases may
have fewer commands.

## Try the counter without running code from a package

1. Save the following declaration as `counter.json`, UTF-8 without a byte
   order mark. This is the declaration in `docs/addons/v1/examples/manifest.json`.
2. Inspect it to see the normalized declaration. This grants no access
   and opens no board.
3. In a trusted, initialized project, preview its lifecycle grant. Preview
   opens the board read-only and creates no journal. It reads stored states
   once and prints six counts on your terminal. No IDs, times,
   prompts or titles appear. The counts reveal workload volume, so keep any
   redirected output private.

```json
{"id":"example.counter","version":"1.0.0","protocol":1,"requires":["task.lifecycle"],"optional":[]}
```

PowerShell

```powershell
Get-Content -Raw counter.json | entomatica addons inspect
Get-Content -Raw counter.json | entomatica addons preview --grant task.lifecycle
```

Linux shell

```sh
entomatica addons inspect < counter.json
entomatica addons preview --grant task.lifecycle < counter.json
```

The reader stops at EOF. On success the preview returns one JSON document.
For example, a synthetic board with seven tasks could produce the following
result. On failure discard any partial output and read the diagnostic.

```json
{"protocol":1,"stage":"local-preview","granted":["task.lifecycle"],"persisted":false,"executed":false,"counts":{"queued":2,"starting":0,"running":1,"review":1,"failed":0,"done":3}}
```

All five declaration fields are mandatory. The entire file including
whitespace is limited to 65,536 bytes. Use a dotted ID of up to 64 ASCII
characters. Each segment starts with a lowercase letter, contains only
lowercase letters, digits and internal hyphens, and cannot end in a hyphen.
Use three unsigned 32-bit decimal version components without leading zeros.
Reject duplicate or unknown fields and unknown or repeated topics, including
repeats across lists. A request for lifecycle in either list is necessary
for preview. Any other required topic blocks it. Other optional topics
remain off.

## Control an add-on

Open **Settings → Add-ons** in the editor or run the following commands
with the `entomatica addons` prefix from the intended project. Replace angle
brackets and their contents with the indicated values.

| Command | User action |
|---|---|
| `describe` | Check operations, known topics, protocol and limits in this engine. |
| `inspect` | Read a manifest on standard input. No publisher verification or approval. |
| `preview --grant task.lifecycle` | Read a manifest on standard input and see one aggregate result. |
| `verify --package <dir> --publisher <key>` | Select an external package directory and independently trusted Ed25519 public key. Review the publisher, ID, target, version, digest, sample and requested topics. |
| `grants` | Inspect effective permissions. Verification alone grants nothing. |
| `status` | Refresh session state, package ID and version, effective topics, isolation backend, lag, gaps and last stop reason. |
| `start --package <dir> --publisher <key> --grant task.lifecycle --digest <digest>` | Request an interactive foreground session for the verified digest. Start is unavailable until the native platform passes its isolation checks. |
| `stop` | End the current session. Starting again requires a new user action. |
| `revoke` | Cancel permission and stop delivery. A prior approval cannot restart the program. |
| `purge` | Clear local add-on status after stopping. Cleaning up a leftover board journal requires a trusted board. |

**Verify package** prompts for the folder and trusted public key. Compare
`compatible` with `available`. The first describes whether the host can
satisfy the declaration. The second tells you whether execution is enabled.
**Start** stays disabled when unavailable. Never grant access from a task,
webview message, saved preference or unattended command.

### What a live session writes

On an enabled platform, starting a live session requires a trusted board
and explicit approval for a temporary change log. Type `START WITH LOG`
in the foreground terminal only if you approve both the session and this
write to the board database. Verification and preview grant neither.

The host installs session-specific SQLite triggers to capture changes in
commit order. The journal holds at most 256 ordered records with local task
IDs, states and a deletion flag. The add-on receives only the approved
projection. The host removes the triggers and journal on stop, revocation
or a handled failure.

**After a crash**, the trigger lease expires within 15 seconds of its last
renewal. Expiry stops new entries. Existing data can remain on disk. Run
`entomatica addons status` in the affected project. If `cleanup_required`
is true, make sure the host is stopped and the board is trusted, then run
`entomatica addons purge`. SQLite files and backups may still contain
deleted pages. Purging cannot guarantee secure erasure.

**Status** and **Grants** show the same session. While active, `lag` counts
pending deliveries and `gaps` indicates lost coverage. After an interruption
or overflow, a new snapshot can recover current state only.

The foreground host keeps the most recent 64 categorical audit entries in
memory and counts older entries it omitted. The final response includes
approval, launch, lost coverage and stop information. Stop, revoke and purge
also report their own action to the caller. No task content appears in this
audit. Grant changes require revocation and a new approval.

**To uninstall**, stop, revoke, then use **Delete stored measurements**
to purge local status. Remove the external package directory through its
installer or file manager. Previously exported data remains under your
control. The board and its tasks do not depend on the package.

## Grant matrix

Only lifecycle has a record schema that an add-on can receive. The board's own
[measurement](measurement.md) keeps records for the other four, and delivers none of
them to an add-on. The remaining names are reserved so
publishers can declare optional future needs. No combination of grants
allows arbitrary queries or access to a joined board record.

| Topic | Protocol 1 behavior | Always excluded |
|---|---|---|
| `task.lifecycle` | Preview counts only. The wire profile carries scoped task and event IDs, revision, state and elapsed milliseconds. | Title, schedule, path, owner and raw timestamps |
| `task.shape` | Reserved for categories and relationships. No delivery. | Prompt, excerpts, filenames and content hashes |
| `run.model` | Reserved for recognized configurations. No delivery. | Credentials, account labels and custom model strings |
| `turn.usage` | Reserved for counters, durations and provenance. No delivery. | Tool arguments, output and reasoning text |
| `task.outcome` | Reserved for grading and check counts. No delivery. | Test output, private feedback and reviewer identity |

A request containing one unapproved topic fails as a whole. Unknown values
do not become zero, an empty record or a successful run. Future extensions
must define exact fields, registries and missing-value semantics before any
new topic can go live. Ento-zon gets the same checks as any other package.

## Trust and retention

Treat the workspace, task, package, webview and wire replies as untrusted.
The installed host, operating system, independent publisher key selection
and user consent surface form the trust boundary. A compromised host or OS
is outside this model. Never connect `follow`, task details or terminal output
to an add-on. Those interfaces can contain private text and account data.

1. Bind approval to a trusted workspace, publisher, package ID and digest,
   protocol, fields, grant generation and retention. Show the exact data
   sample, recipient and stop action before consent. Require a fresh decision
   when any of these change. Optional permissions default off.
2. Allow one owning session per workspace. Other clients inspect status.
   Keep grants session-only. Local categorical status can survive the
   session until purge. Keep raw replies, stderr and measurements out of
   status. After an interruption show a gap rather than inferring completion.
3. Require verified immutable bytes and operating-system isolation. Use
   only private pipes. Deny network, workspace, credential stores, inherited
   secrets, unrelated handles, shell and subprocess access. V1 provides no
   model calls, executable UI, board writes, approval changes, permission
   dialogs from add-ons, automatic discovery or downloads.
4. Recheck authorization before queueing and writing a record. Revocation
   must stop delivery, clear buffers, expire cursors and terminate children.
   Loss of trust calls for immediate termination. Already delivered data
   cannot be recalled.

## Compatibility and migration

| Installed engine and declaration | Result |
|---|---|
| Engine advertises preview only, protocol 1 manifest | Use inspect and preview. Verify the engine version before expecting more verbs. |
| This source revision, protocol 1 manifest | Existing preview is unchanged. Signed inventory verification and session controls are separate. |
| Any protocol major other than 1 | Reject as unsupported. Install a compatible version deliberately. Never try a weaker protocol. |

This revision aligns the former wire draft with the six board states.
Replace assumptions about `cancelled` with explicit handling of
`starting`. Never convert one into the other. Use one stable lifecycle
identity per task within a grant and advance its revision when the observed
state changes. Discard draft cursors. Existing preview manifests require
no rewrite. Breaking changes after release require a new protocol major,
fresh approval and a new handshake.

## Platform support and release conditions

| Target | Hosted support | Evidence needed before activation |
|---|---|---|
| Linux x86-64 | Opt-in, static executables only | Every start requires user, mount, process and network namespaces, Landlock ABI 3 or later, an empty read-only root, sealed image, syscall filter and resource limits. |
| Native Windows x64 | Disabled | Disposable tests exercise AppContainer restrictions, package-scoped Windows Filtering Platform rules, explicit handles and one-process Job Object cleanup. Service loss and credential isolation require separate acceptance. |
| Windows with a Linux payload | No hosted WSL bridge | A separately reviewed broker must enforce equivalent isolation on both sides. |
| Other targets | No executable package support | A separate native backend and acceptance results are required. |

On Linux, `available` indicates that this engine includes the backend.
The kernel still has to allow isolation at launch. If setup fails, keep
using preview. Never relax kernel policy to start an add-on. The process
has no dynamic loader, filesystem scratch or network. Use private memory
within 128 MiB and 30 CPU seconds. Only read, write, exit, exit_group,
brk, mmap, munmap, clock_gettime and rt_sigprocmask are available after
startup. Programs built with Rattle need the last one to start. It only
changes which signals a thread holds back, and SIGKILL still ends the add-on.
The synthetic protocol exercise in tests/addons/linux/counter.c is a
single-case fixture, unsuitable as a general board counter.

For release, demonstrate commit-ordered delivery during
snapshot paging, journal overflow reporting, lease expiry and cleanup
after interruption. For each target, use disposable probes for workspace files, profile,
credentials, network, unrelated IPC, private scratch, child processes,
resource exhaustion and interrupted hosts. Require evidence of one allowed
record with no withheld fields, rejection of a stale grant, loss disclosure,
replay without double counting, clean stop and continued board use after
failure. Test both terminal and editor controls. Record the target, engine
revision, schema and sanitized transcript alongside the results. Publish
examples only for the tested release. To roll back, disable activation
while retaining the preview and revocation controls.
