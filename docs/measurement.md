# Measurement

Measurement records what the sessions on your board used: tokens, times, model and effort names,
checks, verdicts and interruptions. It is off until you start it. It calls no model, sends nothing,
and gives nothing to add-ons.

## Start and stop

In the editor, open **Settings** and then **Measurement**. From a terminal, in the project's folder:

```sh
entomatica measure describe
entomatica measure fields
entomatica measure start --provider codex --read-transcripts --keep 30
```

`describe` lists what each provider can and cannot tell. `fields` shows every kind of record with
invented numbers. Neither reads a session.

`start` shows what it will read and keep, and asks you to type `START MEASURING`. It then runs in
that terminal, where you can watch it. Closing the terminal ends it.

| Command | What it does |
|---|---|
| `measure pause` | Lets go of every file. The time until you resume is marked as a gap and is never read. |
| `measure resume` | Begins anew from that moment. |
| `measure stop` | Ends it. Ctrl+C in its terminal does the same. |
| `measure status` | Shows its state, what you allowed and what is kept. |
| `measure export` | Prints a summary of what is kept. `--events` prints the records, one a line. |
| `measure delete` | Deletes everything kept for this board. Copies that you exported stay. |

Only you can run these. A session on the board cannot, except for `describe` and `fields`.

## What you allow

Each permission is separate, and nothing is on unless you choose it.

| Option | What it allows |
|---|---|
| `--provider NAME` | Measuring this provider's sessions. Repeat it for each of `codex`, `claude`, `antigravity` and `grok`. |
| `--read-transcripts` | Reading the transcript of each measured session. Codex, Claude and Antigravity write their figures there, so they need it. The lines pass through the process, and none of their text is kept. |
| `--count-starts` | Counting every start of a task with these providers. Without it, how much of the work was measured is unknown. |
| `--allow-unreviewed` | Including readings from provider versions that nobody has compared with the reader. Antigravity and Grok never state a version, so they need it. Without it, such readings are only counted. |
| `--keep 7`, `30` or `90` | Keeping the records for so many days. Without it, nothing is kept and you see the summary once, when it stops. |

Only sessions that the board runs after you start are read. A session that was already running
counts from that moment. To find that place, up to the last 4 MiB of its file are read. A session
from before is never added later.

## What is kept, and where

Records are kept under `measurement` in Entomatica's own folder (`~/.entomatica`), one folder for
each board, outside your project. The folder is open to your user only. If that cannot be made
certain, nothing is kept and `start` says so.

Old days are deleted when you start measurement or run one of its commands, and once a day while it
runs. They are not deleted while Entomatica is not used.

Every identity is random and made for one measurement. Prompts, answers, tool arguments, titles,
paths and account names are never recorded, nor are hashes of them. A model or effort name is
recorded only if it is a public one or the provider's own program listed it. Any other becomes
unknown. The numbers still describe your work, so keep an exported file private.

## What each provider tells

| | Codex | Claude | Antigravity | Grok |
|---|---|---|---|---|
| One reading is | a call | a call | a step | a turn |
| Input and cache reads | yes | yes | input can be unknown | yes |
| Cache writes | newer versions | from 2.1.152 | no | yes |
| Output | yes | from 2.1.98 | yes | yes |
| Reasoning tokens | yes | when stated | no | yes |
| Tool waits | per turn | per turn, approvals included | no | per turn |
| Approval waits | no | no | no | per turn |
| Time to the first output | yes | no | no | yes |
| Reasoning time | no | no | no | per turn |
| Versions compared | 0.100 to 0.181 | 2.1 | none | none |

These formats belong to the providers and can change. When a provider's lines stop making sense, it
is no longer read, a gap is marked, and the others go on.

Subagents of Claude are measured from their own files. Those of Codex and Antigravity are counted
as not measured. Grok's are already inside their parent's figures.

## Reading the summary

- A missing number is `null` with a reason, never zero. A sum with a missing part has no `value`.
  Its `known_part` says how much is known.
- `input` includes cache reads and writes. `fresh` is the input without cache reads, plus the output.
- `reasoning` is a part of `output`.
- Waits that overlap count once. `unattributed` is the rest of a turn: generation, queueing and
  transport together. It is not reasoning time.
- `elapsed_ms` is time on the clock and `worker_ms` is the sum for all workers. Workers of 8 and 5
  seconds that start together take 8 seconds and 13 worker-seconds.
- `is_complete` says whether a task's use may be compared with another's. An unmeasured subagent, a
  gap or a session that still runs makes it false.
- `proxies` are indirect signs. They do not measure difficulty or reasoning.

## Your verdict

Only you accept or reject a task. A passing check says only that the check passed. While
measurement runs:

```sh
entomatica measure verdict 12 pass
entomatica measure tag 12 correction
```

The verdicts are `pass`, `partial`, `rejected` and `withdrawn`. A pass after a rejection, a partial
result or a correction is recorded as a pass after rework. The tags are `clarification`,
`scope_change`, `correction`, `approval`, `capacity`, `environment`, `other` and `unknown`.
