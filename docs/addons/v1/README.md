# Protocol 1 counter review

**Synthetic only. Hosted execution remains disabled on every platform.**
The host draft in docs/addons.md governs. At Entomatica ff7c984 it adds the
local preview section to the Ento-zon 57174b0 ADDONS-DRAFT.md snapshot.
The snapshot's wire examples do not imply that a host exists. Keep describe,
inspect and preview unchanged. Never pipe the privileged board feed here.

## Reproduce the exchange

From the repository root, run `python tests/addons/counter.py` with Python 3
and an existing jsonschema installation supporting draft 2020-12. The script
reads fixed files, constructs both sides in memory and compares every byte
with examples/counter.jsonl. It opens no board, launches no package and uses
no provider. The transcript interleaves the two directions for reading.

examples/manifest.json and tests/addons/events.jsonl are copies of the
synthetic manifest and events from Ento-zon specs/fixtures at 57174b0.
Only the host simulator reads the eight source frames. It selects lifecycle
frames 1 and 8, constructs five-field records and assigns fresh sequences 1
and 2. The six withheld records never enter the counter or its drop count.
The mixed subscription fails as a whole. The approved stream yields one
task in done and zero in each other preview bucket. Use this transcript
for documentation so examples track the fixture.

## Codec proposal

counter.schema.json describes the lifecycle-only subset. Validate wire
objects against the root and the expected direction and method definition
in $defs. Validate standalone declarations against manifest and package
separately. Other topic names can appear in requests but have no approved
record codec here. Reject their delivery. Unknown fields fail closed.

| Sender | Method | Receiver obligation |
|---|---|---|
| Host | hello | First exchange only. Echo fresh random nonce, protocol and verified ID within 5 seconds. The demo nonce is synthetic. |
| Add-on | subscribe | Check every topic and optional cursor before allocating a stream. |
| Add-on | snapshot | Bind page tokens to one topic and cut. Return at most 50 records within the frame limit. Null next ends paging. |
| Host | event | No request ID. Sequence from 1 per stream. Apply each event ID and revision once within scope. |
| Add-on | ack | Accept highest contiguous processed sequence. Repeat last ACK idempotently. Reject future, foreign and backward ACKs. |
| Host | health | Return counts within 5 seconds or mark stale. |
| Host | shutdown | Stop access first. Reply and exit within 2 seconds. Kill immediately on lost trust. |

The eventual Rust decoder must bound reads before allocation to 65,536
bytes including LF, require one UTF-8 object, reject duplicate keys at all
levels, depth above 16, non-integer numeric syntax and out-of-range values.
This profile proposes the interoperable integer ceiling 2^53−1. Check
whole strings including trailing control characters. Require unique IDs
among at most 16 pending calls per sender. Match replies to pending methods.
Return typed errors only. Only transient unavailable permits manual retry.
Reject any major other than 1 with unsupported_version and no downgrade.

Retain the existing manifest parser's 64 KiB, u32 version component and
cross-list uniqueness checks beyond schema validation. The proposed package
envelope uses a flat inventory of unique file names and a separate manifest
digest. Require an exact target match, an entry in the inventory and verified
sizes and digests for all bytes. Reject aliases, links and extra files.
Signature encoding, signed byte representation and publisher trust policy
remain open. No envelope can authorize execution today.

## Grant decisions

Apply every row before delivery. A missing or unknown prerequisite denies
access. An installed program running as the user could bypass projection
and read the workspace directly. Keep verification and containment in the
host, outside the pure decision and projection functions.

| Condition | Host action |
|---|---|
| No visible user activation, untrusted workspace or missing consent | Deny. A saved choice cannot start a session. |
| Publisher, immutable digest, workspace, protocol, fields or retention differ from approval | Require new approval. |
| Required topic unavailable or any requested topic outside effective grants | Deny the entire request. Optional topics start off. |
| Isolation absent or unproven | Return isolation_unavailable. Keep local preview available. |
| Stale generation at enqueue or write, revoked approval or lost trust | Cancel writes, purge buffers, invalidate cursors and terminate descendants. Previously delivered data cannot be recalled. |
| All checks pass in a future host | Construct only scoped task ID, event ID, positive revision, state and elapsed milliseconds. Never serialize a board task. |

Proposed Rust entry points are grants::allow_delivery for the pure decision
and projection::lifecycle for typed construction. Scope IDs and cursors by
workspace, package and grant epoch. Limit to five streams, 256 unacknowledged
frames per stream and 16 MiB total. Overflow ends the affected stream without
blocking board writes. On loss or expired cursor, show a persistent gap and
require a new snapshot. Never infer missing history.

## Platform release hold

| Target | Current support | Evidence required for hosted mode |
|---|---|---|
| Linux x86-64 | Local preview only | Demonstrate namespace, filesystem, syscall and resource controls together, including parent death. |
| Windows x64 | Local preview only | Demonstrate restricted AppContainer, explicit handle inheritance and one-process kill-on-close Job Object. |
| Windows with Linux payload | No hosted WSL bridge | Independently demonstrate equivalent enforcement on both sides. |

Use disposable probes for workspace, profile, credentials, network, inherited
handles, unrelated IPC, subprocesses and private scratch. A successful
in-memory exchange establishes none of these protections. The simulator
scripts replies and does not exercise live deadlines, signature verification,
revocation races, recovery, overflow or board availability after failure.

Before integration, resolve the draft's cancelled state versus the preview's
starting state. The fixture uses only shared states. Reject unmapped states
instead of folding them into another bucket. Also settle revision ordering
across distinct event IDs before using arrival order outside this fixture.
