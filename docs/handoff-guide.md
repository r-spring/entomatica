<!-- Adapted from docs/agents/HANDOFF-FORMAT.md (r-spring/entomatical, development/entomatica at 1a7e7f0, GNU GPL version 3 by its LICENSE file). Redesigned for Entomatica Handoff Schema v2: YAML frontmatter, execution-first two-tier layout (required self-contained Handoff prompt + on-demand supporting context), preflight drift checks, hard boundaries before plan, dirty/in-flight disposition, read-first vs reference pointers, locked decisions & dead ends, and pre-save gate. -->
# Writing a handoff doc (`entomatica-handoff/v2`)

A handoff is an **executable contract** for a zero-context session, not a progress journal. Write it so the receiving agent starts in the right workspace, verifies nothing drifted, obeys every boundary, loads only the context it needs, and executes faithfully on turn 1.

## Architecture: Two Tiers, Zero Duplication

1. **Frontmatter (machine-readable metadata)** — exact timestamp, author, status, branch, commit, worktree path, dirty flag, and open-question count.
2. **Tier 1 — `## Handoff prompt` (REQUIRED, 200–450 words, placed FIRST)** — the self-contained launch prompt delivered by `entomatica add --handoff`, **Load handoff…**, and overflow `continue`. Everything the fresh session needs to start accurately and stay inside bounds lives here.
3. **Tier 2 — Supporting Context & Evidence (200–750 words, read on demand via `Full handoff: <path>`)** — verification evidence, dirty/in-flight file details, settled decisions, dead ends, secondary pointers, and open-question rationale. **Do not repeat Tier 1's plan or guardrails here.**

Total target: **400–1,200 words**. Past ~1,500 words, move bulky details (logs, tables, specs) into linked files and point to them.

## Frontmatter (required)

Start the file with YAML frontmatter populated from real tool output (`git rev-parse`, `git status --short`), never memory:

- `schema`: `entomatica-handoff/v2`
- `created`: ISO-8601 timestamp with timezone offset (e.g. `2026-12-26T15:00:00-07:00`)
- `written_by`: task number or session label (e.g. `task #61`)
- `status`: `not_started` | `partial` | `blocked` | `ready_for_review`
- `branch`: current git branch name
- `commit`: current short `HEAD` SHA
- `worktree`: plain absolute forward-slash path to the active worktree or repo root
- `dirty`: `true` or `false` (uncommitted edits, untracked files, or in-flight work)
- `open_questions`: integer count of blocking user questions (`0`–`3`)

## Tier 1: `## Handoff prompt` (required, in this order)

Use `###` subheadings inside `## Handoff prompt` (Entomatica extracts the entire `## Handoff prompt` section up to the next `##` heading, then appends `Full handoff: <absolute path>` and any unmentioned file paths from Tier 2).

1. **`### Mission & Acceptance Gate`** (≤ 50 words). One concrete, checkable end state + the exact command or observable criterion that proves it is done + a one-clause reason.
2. **`### Workspace & Baseline`** (≤ 40 words). Repo root, active worktree path (if separate), branch, `HEAD` commit, and whether uncommitted/in-flight files exist (`clean` or pointer to `## State` → Dirty / In-Flight).
3. **`### Preflight Re-Check (Run First)`** (≤ 60 words). 1–3 fast read-only commands the receiving agent MUST run before editing (e.g. `git status --short`, `git log -1 --oneline`, targeted check) with expected results, plus the drift rule: if output diverges from Baseline/State, stop and reconcile before editing.
4. **`### Hard Boundaries (Do Not)`** (≤ 120 words). Placed **before** the plan so guardrails govern every step: forbidden paths or actions, permission limits, scope exclusions, what NOT to redo, and dated user decisions (`User, YYYY-MM-DD: <decision>`).
5. **`### Execution Plan`** (≤ 180 words, 2–7 numbered steps). Imperative, ordered steps. Every step names target files/symbols and ends with `Done when: <checkable condition>`. Tag any step waiting on user input with `[BLOCKED ON Q1]`.
6. **`### Read First (Required Context)`** (≤ 80 words, **at most 5 items**). ONLY the exact files, line ranges, or symbols the agent MUST read before editing (`C:/Users/me/repo/src/x.rs:42-90` (`fn_name`) — why). Keeps context lean and prevents flooding the window.
7. **`### Stop & Escalate`** (≤ 60 words). List any blocking `Q1`–`Q3` inline (or `None — proceed within Hard Boundaries`), plus fidelity rules: do not invent missing requirements or commands, do not widen permissions, stop and ask if blocked, and run the Acceptance Gate before claiming done.

## Tier 2: Supporting Context (in this order, omit only if genuinely empty)

1. **`## State`** (≤ 250 words). Current reality **now** — never a chronological diary of past releases. Four buckets:
   - **Verified:** Each claim paired with direct evidence from this session (`<command>` → `<result>`, commit `<sha>`, or test). Compress older shipped history into 1 line pointing to `git log` or a ledger.
   - **Unverified:** Anything not confirmed by a tool result in this session, each with the command to verify it before building on it. Never state unverified claims as fact.
   - **Dirty / In-Flight:** Every uncommitted edit, untracked artifact, stash, or active subagent/process, with an explicit disposition (`keep & review`, `finish`, or `discard`). Write `None.` if clean.
   - **Not Started:** Remaining scoped items not yet begun.
2. **`## Locked Decisions & Dead Ends`** (≤ 180 words).
   - **Locked decisions:** Settled choices (`<Owner>, <YYYY-MM-DD>: <decision> — because <1-line reason>. Do not revisit.`) so the fresh session never undoes intentional choices.
   - **Dead ends:** Tried-and-dropped approaches (`Tried <X> → failed because <Y>. Do not repeat.`).
3. **`## Reference Pointers`** (≤ 120 words). Secondary specs, logs, check commands, and evidence files to consult **only if needed** (not upfront). Plain absolute forward-slash paths in backticks (`C:/Users/me/repo/src/x.rs:10` or `/home/me/repo/src/x.rs`), never escaped links.
4. **`## Open Questions`** (≤ 100 words, **at most 3**). Decisions that belong to the user and change scope, permissions, or acceptance. Each states `Blocks: Step N` and `Default if no reply: <suggested answer>` (or `None — must ask before Step N`). Never guess an open answer into State.

## Context & Fidelity Rules

- **Verify before writing:** Every `Verified` claim and frontmatter git field must come from a tool result in this session. Anything unverified goes under **Unverified**.
- **Point, do not paste:** Never paste diffs, long logs, file contents, or multi-release chronicles. Point to exact paths (`path:start-end`), commits, or `git log`.
- **Preserve exact identifiers:** Keep paths, branch names, SHAs, CLI flags, symbols, test names, and error strings verbatim.
- **No secrets or private leaks:** Never write tokens, passwords, keys, cookies, or personal emails; reference secret names or stores only.
- **Pre-save self-check (required before replying):**
  1. Frontmatter `branch`, `commit`, and `dirty` match live `git` output.
  2. `## Handoff prompt` is self-contained: an agent reading ONLY `## Handoff prompt` knows the goal, boundaries, preflight check, first steps, and `Read First` files.
  3. Every `Verified` item cites session evidence; unconfirmed items are in `Unverified`.
  4. `Read First` has ≤ 5 items; `Open Questions` has ≤ 3 items.
  5. Total document is ≤ 1,200 words (or heavy details were moved to linked files).

## Where to Save & Lifecycle

Save directly in the **project folder** (never inside a task's worktree):

`<project>/docs/handoffs/<yyyy-mm-dd>-<short-kebab-name>.md`

- `entomatica handoffs` lists `*.md` newest first by filename date (then mtime) and ignores `README.md`. A project-local `docs/handoffs/README.md` overrides this default guide.
- `entomatica add --handoff NAME` (or **Load handoff…**) extracts `## Handoff prompt`, appends `Full handoff: <absolute path>` and any unmentioned paths from Tier 2, and uses the `# H1` title unless overridden. `entomatica handoffs --show NAME` previews the exact prompt.
- `entomatica handoffs archive NAME` moves a finished handoff to `docs/handoffs/archive/` with a dated banner.

## Template

```markdown
---
schema: entomatica-handoff/v2
created: 2026-12-26T15:00:00-07:00
written_by: task #N
status: partial
branch: <branch>
commit: <short-sha>
worktree: C:/Users/me/repo/.entomatica/worktrees/N
dirty: false
open_questions: 0
---

# Handoff: <short action-oriented title>

## Handoff prompt

### Mission & Acceptance Gate
<One checkable end state>, because <one-clause reason>.
**Acceptance gate:** `<exact command>` passes (or `<exact observable result>`).

### Workspace & Baseline
- Repo: `C:/Users/me/repo` · Worktree: `C:/Users/me/repo/.entomatica/worktrees/N` (or `same as repo`)
- Branch: `<branch>` at `<short-sha>` · Working tree: `clean` (or `dirty — see State → Dirty / In-Flight`)

### Preflight Re-Check (Run First)
1. Run `git -C "C:/Users/me/repo/.entomatica/worktrees/N" status --short` and `git -C "C:/Users/me/repo/.entomatica/worktrees/N" log -1 --oneline` — expect `<clean/listed files>` at `<short-sha>`.
2. Run `<fast verification command>` — expect `<expected result>`.
If output diverges from Baseline or State, stop and reconcile before editing; do not overwrite silently.

### Hard Boundaries (Do Not)
- Do not touch `<path or subsystem>`.
- Do not <forbidden action, e.g. push, widen permissions, add dependencies, redo verified Step X>.
- <User>, <YYYY-MM-DD>: <binding decision>.

### Execution Plan
1. <Action on exact file/symbol>. Done when: `<command or observable check>`.
2. <Action on exact file/symbol>. Done when: `<command or observable check>`.
3. `[BLOCKED ON Q1]` <Action>. Done when: `<command or observable check>`.

### Read First (Required Context)
- `C:/Users/me/repo/src/file.rs:10-80` (`symbol_name`) — <why you must read this before editing>.
- `C:/Users/me/repo/tests/test_file.rs` — <test harness conventions>.

### Stop & Escalate
- Open questions: None — proceed autonomously within Hard Boundaries. (Or: `Q1` blocks Step 3 — see `## Open Questions` in Full handoff; complete unblocked steps first, then ask.)
- Do not invent missing requirements, commands, or thresholds. Never widen permissions. Run the Acceptance Gate before reporting done.

## State

Verified:
- <item>. Evidence: `<command>` → `<result>` / commit `<sha>`.

Unverified:
- <item>. Verify with: `<command>` before building on it.

Dirty / In-Flight:
- None. (Or: `path/to/file` — <what it contains>; disposition: `keep & review | finish | discard`.)

Not Started:
- <remaining scoped item>.

## Locked Decisions & Dead Ends

Locked decisions:
- <Owner>, <YYYY-MM-DD>: <decision> — because <1-line reason>. Do not revisit.

Dead ends:
- Tried <approach> → failed because <reason>. Do not repeat.

## Reference Pointers
- `C:/Users/me/repo/docs/spec.md` — <secondary background, read only if needed>.
- Checks: `<command>`.
- Evidence: `C:/Users/me/repo/path/to/log.txt`.

## Open Questions
- None. (Or: `Q1:` <question>? Blocks: Step N. Default if no reply: `<suggested answer>` / `None — must ask`.)
```
