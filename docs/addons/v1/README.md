# Protocol 1 wire reference (retired in v0.34)

> **Retired:** Protocol 1 was replaced by [Add-on System v2](../v2/README.md) in Entomatica v0.34. This document is kept as a historical wire reference for the frozen `tests/addons/events.jsonl` fixture.

The host owns authorization. A client cannot request a new grant over the
wire. The current v2 topic matrix, user controls and platform status are in
`docs/addons.md` and `docs/addons/v2/`. See `packages.md` for historical v1
signing details. **These exchanges use synthetic data.**

## Historical no-network counter fixture

The standalone v1 Python counter simulator (`tests/addons/counter.py`) was
removed when Protocol 1 was retired in v0.34; the archived synthetic fixture
transcripts remain in `examples/counter.jsonl`, `examples/recovery.jsonl`,
and `tests/addons/events.jsonl` for reference. In that fixture:

1. The counter declares only `task.lifecycle` in `examples/manifest.json`.
   A second request tries to combine it with `turn.usage`. The entire request
   is denied. The counter then requests lifecycle alone.
2. Only the host simulator reads the eight synthetic input frames. It
   selects frames 1 and 8, copies five fields from each and assigns fresh
   stream sequences 1 and 2. The six excluded records do not enter the
   counter and do not count as dropped deliveries.
3. The task moves from running to done. Expect one done and zero in every
   other bucket. Count the latest state per scoped task, never the number
   of deliveries.

The manifest and input in `tests/addons/events.jsonl` come from Ento-zon
specs/fixtures at revision 57174b0. That frozen fixture uses different event
IDs for two observations of one task. Keep those example IDs for fixture
parity. The Rust projection uses a stable ID with increasing revisions as
shown in `examples/recovery.jsonl` below. Do not reuse any fixture ID, key,
nonce or cursor as live state.

The separate Rust counter example is a trusted, disposable test program
for remote CI. It exercises the host session over pipes. Do not install it
as a package. Neither a simulation nor a pipe exchange establishes sandbox
isolation.

## Temporary host journal

Live activation requires a trusted board and explicit terminal approval
with `START WITH LOG` on an enabled platform. The preview remains read-only.
The host uses session-specific triggers in the board database to retain
up to 256 changes in commit order, including local task IDs, states and a
deletion flag. These are host records. Only scoped lifecycle projections
enter the stream. The journal limit is separate from each stream's
unacknowledged delivery limit. A snapshot cannot recover lost transitions.

Stop, revoke and handled failures remove the triggers and journal. If the
host crashes, the trigger lease expires 15 seconds after the last renewal.
Expiry stops recording but leaves cleanup to the user. Check
`entomatica addons status` for `cleanup_required`. When true, run
`entomatica addons purge` on the trusted board after the host has stopped.
SQLite files and backups may retain deleted pages. Never resume a prior
session's cursors from a leftover journal.

## Decode a frame

Each direction uses its own private pipe. Read one UTF-8 object terminated
by LF, at most 65,536 bytes **including LF**. Enforce the bound while
reading. Reject invalid UTF-8, duplicate keys at any depth, nesting above
16, unknown fields and floating-point or out-of-range counters. Integers
range from 0 through 9,007,199,254,740,991. Revision and sequence start
at 1. Opaque tokens contain 1–128 ASCII letters, digits, hyphens or
underscores. Treat them as case-sensitive strings.

Use JSON Schema draft 2020-12 in `counter.schema.json`. The root validates
one frame. The named definitions are also entry points.

| Definition in `$defs` | Use |
|---|---|
| `manifest`, `package` | Validate separate files before considering a launch. |
| `topic` | Recognize declared topic names. Only lifecycle has a deliverable record. |
| `lifecycle` | Validate a projected lifecycle record. |
| `error`, `failure` | Validate a typed error and a complete error reply respectively. |
| Method name, then method name plus `Reply` | Check the message against the outstanding call and sender. `event` has no reply. |

A schema cannot detect duplicate keys discarded by a parser, measure source
bytes, enforce a u32 version component, compare topics across declaration
lists, authenticate a publisher or check call order. Apply those rules
separately. Never pass unvalidated data on to another component.

Requests carry `id`, `method` and `params`. IDs must be unique per sender
until the reply. Protocol 1 allows up to 16 outstanding calls in either
direction. This host serializes its own requests. A response echoes the
ID and contains exactly one of `result` or `error`. Match the pending method
before parsing a success. Notifications omit the ID.

| Sender | Method | Required behavior |
|---|---|---|
| Host | `hello` | First exchange only. Echo the fresh random nonce, protocol and approved add-on ID within 5 seconds. A nonce binds the session. Package verification supplies identity. |
| Add-on | `snapshot` | Request one topic. Continue using the returned page token until `next` is null. Each page has up to 50 records and fits the frame limit. |
| Add-on | `subscribe` | Request unique topics with an optional cursor. Check the complete set before granting a stream. |
| Host | `event` | One current revision, scoped to a stream. No direct response. |
| Add-on | `ack` | Report the highest contiguous sequence processed on that stream. The result gives the resume cursor. |
| Host | `health` | Ask every 5 seconds. Reply with active or stale and accepted and dropped counts within 5 seconds. Treat missing health as stale. |
| Host | `shutdown` | End access before sending. Reply with an empty object and exit within 2 seconds. On loss of trust terminate immediately. |

## A snapshot, two changes and a replay

The following is the complete synthetic exchange in
`examples/recovery.jsonl`. The nonce and tokens are deliberately short
examples. No task text or global identifiers cross the pipe.

```jsonl
{"id":"h1","method":"hello","params":{"protocol":1,"nonce":"demo","grants":["task.lifecycle"]}}
{"id":"h1","result":{"protocol":1,"nonce":"demo","id":"example.counter"}}
{"id":"s1","method":"snapshot","params":{"topic":"task.lifecycle"}}
{"id":"s1","result":{"records":[{"task_id":"t1","event_id":"e1","revision":1,"state":"starting","elapsed_ms":0}],"next":null,"cursor":"cut"}}
{"id":"s2","method":"subscribe","params":{"topics":["task.lifecycle"],"cursor":"cut"}}
{"id":"s2","result":{"topics":["task.lifecycle"],"stream":"counter"}}
{"method":"event","params":{"stream":"counter","seq":1,"topic":"task.lifecycle","record":{"task_id":"t1","event_id":"e1","revision":2,"state":"running","elapsed_ms":200}}}
{"id":"a1","method":"ack","params":{"stream":"counter","seq":1}}
{"id":"a1","result":{"cursor":"c1"}}
{"method":"event","params":{"stream":"counter","seq":2,"topic":"task.lifecycle","record":{"task_id":"t1","event_id":"e1","revision":3,"state":"done","elapsed_ms":9200}}}
{"id":"s3","method":"subscribe","params":{"topics":["task.lifecycle"],"cursor":"c1"}}
{"id":"s3","result":{"topics":["task.lifecycle"],"stream":"counter"}}
{"method":"event","params":{"stream":"counter","seq":2,"topic":"task.lifecycle","record":{"task_id":"t1","event_id":"e1","revision":3,"state":"done","elapsed_ms":9200}}}
{"id":"a2","method":"ack","params":{"stream":"counter","seq":2}}
{"id":"a2","result":{"cursor":"c2"}}
{"id":"a3","method":"ack","params":{"stream":"counter","seq":2}}
{"id":"a3","result":{"cursor":"c2"}}
{"id":"h2","method":"health","params":{}}
{"id":"h2","result":{"state":"active","accepted":2,"dropped":0}}
{"id":"h3","method":"shutdown","params":{"reason":"stop"}}
{"id":"h3","result":{}}
```

The snapshot establishes one starting task. The counter applies sequence 1
and saves cursor `c1`. Sequence 2 reaches the counter before it resumes
from `c1`. The same stream replays sequence 2 with identical content. The
counter still shows a single done task. A duplicate acknowledgement returns
the same `c2`. A backward, future or foreign sequence is invalid.

## Record meaning and recovery

* Within one workspace, package and grant generation, `task_id` identifies
  the task and `event_id` identifies its lifecycle record. Neither survives
  a change of scope. Keep the highest revision for that identity. An exact
  replay changes no totals. Conflicting content at the same revision is a
  reason to discard the view and resynchronize.
* `state` is queued, starting, running, review, failed or done. Reject other
  states. `elapsed_ms` measures elapsed time from first observation in this
  session to the last observed state transition. It begins at zero. Do not
  infer billing, wall-clock task duration or intervening unseen states.
* Use a snapshot to establish current state before subscribing. Keep one
  snapshot in progress. Page tokens are single-use. Retain the same cut
  cursor until the final page, then present it with the same topic set.
  The host reserves a stream to cover changes during paging. Never combine
  independent snapshots into a claim of simultaneous observation.
* Resume with the latest ACK cursor only while the stream and host epoch
  remain live. Replay can repeat previously delivered records. Restarting
  the host, changing grants or losing retained state invalidates old cursors.
  Do not infer completion from silence.
* Limit the projection to 4,096 tasks. A larger board must report overflow
  instead of exposing a partial count. Keep at most five streams, 256
  unacknowledged records per stream and 16 MiB of retained data per add-on.
  On overflow, end the affected stream without holding a board transaction.
  Deleting a task also invalidates the view because v1 has no deletion
  record. A stale ACK may report overflow. Show a gap, discard the old view
  and take a fresh snapshot. Keep the gap visible after recovery. Current
  state cannot recreate missing history.

## Handling failures

Errors contain only `code` and `retryable`. Display explanations supplied
by the trusted host. Never relay arbitrary diagnostics or package stderr.

| Code | User or client action |
|---|---|
| `invalid_request`, `unknown_method` | Correct the message shape, order or method before reconnecting. |
| `unsupported_version` | Use protocol 1. Do not silently downgrade. |
| `denied`, `revoked` | Stop. Review the package and grant in the trusted client. A mixed request receives no partial grant. |
| `isolation_unavailable` | Leave executable access off and use the local preview. |
| `cursor_expired`, `overflow` | Mark incomplete coverage. Start a fresh snapshot when authorized. |
| `unavailable` | Only a transient failure with `retryable` true permits manual retry without changing configuration. |

Do not restart automatically or expand permissions to recover.
