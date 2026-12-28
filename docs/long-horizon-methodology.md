# Long Horizon: Legacy Integration, Algorithm & Methodology (Deprecated)

> **Deprecated:** The built-in Long Horizon surface (`entomatica.experimental.longHorizon`, `entomatica horizon` / alias `entomatica ento-zon`, `src/horizon.rs`, `src/horizon_algo.rs`, and `vendor/longhorizen/`) is deprecated in favor of:
> - **Ento-zon v2** — the standalone Verified-Rust native add-on (`ento.zon`) built for Entomatica Add-on System v2 (`entomatica addons install` / `enable ento.zon` / `start ento.zon`; see [docs/addons.md](addons.md)), and
> - **`entomatica measure`** — strictly opt-in, zero-PII session measurement (see [docs/measurement.md](measurement.md)).
>
> **Kept compatible during migration:** Finish **Pass / Miss** grading (`finish --pass`/`--miss`, done-card grading, `horizon grade`), **`entomatica horizon checks`** (GitHub check results for finished commits), all existing `entomatica horizon` (and `entomatica ento-zon`) CLI subcommands, and the shared `~/.longhorizen/` data folder remain intact.

**Policy:** `horizon-control-v1` (legacy shadow & advisory mode; zero automatic model calls)

**Repository boundary:** LongHoriZen remains a separate legacy repository for controlled studies, paired comparisons, research queues, and offline probes. New measurement validation, cohort selection, and Optimize Plan features live in the separate **Ento-zon** v2 add-on. Entomatica retains only this deprecated, strictly opt-in compatibility adapter (`src/horizon.rs`, `src/horizon_algo.rs`, and the synced `vendor/longhorizen/` embedding library).

---

## 1. Opt-In Experimental Contract (Off by Default)

Long Horizon follows the same experimental toggle model as Meta Lord:

1. **Global setting default is `false`:** `entomatica.experimental.longHorizon` defaults to `false`. When off, nothing appears on the board, no passive telemetry is written, and normal Entomatica behavior is untouched.
2. **Per-workspace activation:** Enabling `entomatica.experimental.longHorizon` in a workspace's `.vscode/settings.json` (or `.code-workspace`) reveals the **Long Horizon On / Off** toggle pill across all board layouts (Control Desk, Lanes, Inbox, Focus, Table, and workspaces) and turns on passive data accumulation (`horizon.auto = 1` in `.entomatica/board.sqlite3`) unless explicitly paused by clicking the pill.
3. **Zero hidden model calls & zero PII:** Entomatica never calls any model or provider automatically for classification, routing, or control checks. Every telemetry line and outcome receipt contains only SHA-256 hashes, canonical enums, and integer measurements — never raw prompts, titles, file paths, emails, code snippets, or secrets.

---

## 2. Empirical Research Basis

Every threshold and rule in `src/horizon_algo.rs` is grounded directly in the LongHoriZen studies (`Card-Study.md`, `DELIVERY-STUDY.md`, `Research-Hub.md`, `ROADMAP.md`):

| Research Finding | Measured Evidence | Operational Rule in `horizon-control-v1` |
|---|---|---|
| **Deterministic checks beat prose arithmetic** | 6 tested model settings missed an arithmetic count embedded in prose; local code passed 9/9 structured checks at 0 tokens; grouping 20 short counts cut worker tokens by 74%. | `QueueStrategy::LocalDeterministicFirst` before queueing an LLM on structured counts/boundaries/ticks. |
| **Role predicts turn shape better than prompt length** | 72% of delegated tasks finished in 1 turn vs 22% of monolithic root tasks; 80% of all recorded turns came from the 4+-turn long tail. | Pre-execution `HorizonClass` separates `Atomic` (turn budget 2) from `LongHorizon` (turn budget 4 + coordinator decomposition). |
| **Spec/contract ambiguity drives retry waste** | 81% of measured retry tokens came from ambiguous motion/join contracts; 3 blind retries on one motion miss burned 46,968 tokens without fixing the endpoint. | `MAX_SAME_DEFECT_RETRIES = 1`, `ControlSignal::TightenSpecFirst` after 2+ human clarifications or repeated check misses, and `ControlSignal::CircuitBreak` at 3+ attempts/failures. |
| **Structured checkpoints preserve constraints** | Compact structured checkpoints kept 10/10 answers vs 9/10 for chronological history while cutting packet bytes 36.8%. | `ControlSignal::CheckpointDue` triggers at turn 4 (turn 2 for atomic/delegated) to write `(progress, constraints, verified, next_step)`. |
| **Capacity stops are not quality failures** | Usage-limit stops and host interruptions distort model quality if mixed with reasoning failures. | `ControlSignal::SwitchCapacity` keeps the same tier on another account/provider; capacity reserve holds providers at `<= 5%` headroom. |
| **No unverified blanket model ranking** | Small samples and unmeasured histories cause overconfident routing. | Minimum `5` independent starts, Laplace pass floor `>= 70%`, complete token metering, and explicit honest holds (`sparse_evidence`, `below_quality_floor`, `manual_decision`). |

---

## 3. The 5-Stage Control & Routing Algorithm (`src/horizon_algo.rs`)

Implemented in pure, zero-I/O, zero-float Rust (exact integer & basis-point arithmetic `0..=10_000`, verified with compile-time assertions and `#[cfg(kani)]` harnesses):

### Stage 1 — Pre-Execution Prompt Shape & Horizon Classification
Strictly before execution (zero post-hoc feature leakage from turns, duration, or tokens), Entomatica computes:
- Canonical 6-tuple bucket `(family, operation, complexity 1..5, difficulty 1..5, role, sources)`.
- Structural cues `PromptShape`: word-count bucket (`0..3`), multi-step/wave cue count, explicit acceptance cue, cross-source reconciliation cue, deterministic math cue, consequential-action cue, parent/dependency topology.
- `HorizonClass` and `QueueStrategy`:
  - `Consequential` -> `ManualGate` (irreversible/release/delete/billing actions always stay manual).
  - `Atomic` (local arithmetic cue) -> `LocalDeterministicFirst`.
  - `LongHorizon` (`C >= 3` or `D >= 3` or coordinator/join/3+ steps without parent) -> `DecomposeCoordinator` (turn budget `4`).
  - `Atomic` (delegated `C <= 2, D <= 2`, single source) -> `StandaloneDirect` (turn budget `2`).
  - `BoundedMulti` -> `StandaloneDirect` (turn budget `4`).

### Stage 2 — Capacity- & Recovery-Aware Model Routing (Shadow Mode)
Candidates from `~/.longhorizen/catalog-v1.json` and accumulated passive telemetry (`~/.longhorizen/telemetry/*.jsonl`) are filtered against live Entomatica provider headroom (`remaining_pct > 5`, `!capped`) and scored in exact integer arithmetic:

1. **Laplace pass estimate (bps):**
   $$\hat{p}_{\text{bps}} = \text{round}\!\left(\frac{(\text{passed} + 1) \times 10000}{\text{starts} + 2}\right), \quad \text{floor: } (\text{passed} + 1) \times 10000 \ge 7000 \times (\text{starts} + 2)$$
2. **Expected Cost Through Acceptance (ECTA) with attention weighting:**
   $$\text{ECTA} = T_{\text{first}} + \text{round}\!\left(\frac{(10000 - \hat{p}_{\text{bps}}) \cdot T_{\text{followup}}}{10000}\right) + \text{AttentionPenalty}(\text{intervention\_rate\_bps})$$
   where `AttentionPenalty` adds up to `+10%` proportional to observed human-intervention rate so autonomous tiers beat tiers that constantly stall waiting for operator input.
3. **3-tier evidence ladder with honest uncertainty:**
   - `ExactScope` `(family, C, D, operation, role, sources)` (100% tier weight)
   - `FamilyBucket` `(family, C, D)` (80% tier weight)
   - `NeighborPrior` distance-1 `(C ± 1 or D ± 1)` (55% tier weight, clearly marked advisory)
   - `Abstain` with explicit `hold_reason` whenever sample size `< 5`, quality `< 70%`, telemetry is incomplete, or capacity reserve is hit.

### Stage 3 — Passive Lifecycle Telemetry Accumulation
Whenever `horizon.auto` is ON for a workspace, Entomatica appends anonymized `TelemetryEpisode` JSONL records to `~/.longhorizen/telemetry/<project_hash>.jsonl` across the full lifecycle:
- **`task_queued`** (`add`): pre-execution bucket, horizon class, queue strategy, and shadow-mode prediction (persisted in task fact `horizon_prediction` so calibration has zero hindsight bias).
- **`task_started`** (`start`): attempt number, queue wait time, initial provider/model/effort.
- **`task_requeued` / `task_switched` / `task_continued` / `task_stopped`**: mid-flight retries, model/effort escalations, provider failovers, and stops.
- **`task_settled`** (`finish`, `merge`, `done`, `discard`, `close`, `delete`): end-to-end episode uniting turns, active/elapsed seconds, queue wait, human interventions (`needs_you`), check pass/fail counts, limit hits, child subtask count & distinct providers, anonymized diff counts (`files_changed`, `insertions`, `deletions`), transcript tokens (total + fresh), quota delta bps, verdict (`pass`/`fail`), and whether the actual tier matched the pre-execution shadow recommendation.
- **`task_graded`** (`horizon grade`): the user's pass or miss on a task already done. It is a copy of the settled episode with the verdict, and readers put it on that episode, so nothing is counted twice and the last grade wins. No model grades.
- **`task_checked`** (`horizon checks`, and every Finish): what the project's own GitHub checks said of the commit an earlier task was finished at. It is read with `gh`, for tasks that changed something and only for 14 days, and runs nothing on this computer. A failure counts only when the commit checked before it had passed, so a task is not blamed for another's.
- **Signs of trouble**: for each model and effort, the insights count tasks that were discarded, failed a check, were given a stronger model or effort, were started over in a new conversation, or were taken up again after they were done. They are weaker than a grade, so they stand beside the grades and routing never uses them.
- **`interrupted`**: a task whose session was stopped and that was not finished, merged or graded. Finish stops an open session itself, so a finished task is never one.
- **`entomatica horizon backfill`**: idempotently imports already-settled cards from the board's SQLite history without creating duplicates.

### Stage 4 — Tight Execution Control & Cause-Based Escalation
`entomatica horizon control` (and the board's Long Horizon Inspector) continuously evaluates active/review tasks with zero model calls:

| Condition | Signal | Methodology Action |
|---|---|---|
| Active usage limit | `switch_capacity` | Keep the same tier; move to an account/provider with headroom. |
| `attempts >= 3` or `checks_failed >= 3` | `circuit_break` | Stop blind retries; inspect contract/diff, add a deterministic check, or decompose. |
| `human_interventions >= 2` or repeated check failure (`>= 2` with 0 passes) | `tighten_spec_first` | Add a typed example and explicit acceptance check before paying for higher effort. |
| Single clean failure (`attempts <= 2`, `checks_failed <= 1`) | `escalate_tier` | Attach concrete diagnosis and step up one effort or model tier. |
| `turns >= checkpoint_turn_budget` (`4` or `2`) | `checkpoint_due` | Write a structured checkpoint (`progress`, `constraints`, `verified`, `next_step`) or hand off to a fresh worker / split delegated slices. |

### Stage 5 — Closed-Loop Calibration & Promotion Gates
`entomatica horizon insights [--all-projects] [--json]` computes live calibration from accumulated passive telemetry:
- Turn-tail concentration (`1-turn`, `2–3 turns`, `4+ turns`, and share of all turns spent in the 4+ tail)
- Delegated vs monolithic 1-turn completion rates
- Retry rate, escalation rate, limit-hit rate, intervention rate, retry token share, median queue wait
- Shadow-mode Brier score (fixed-point millionths; `0.250` = uninformative 50% baseline) and match-vs-override pass rates
- Prioritized **Evidence Gaps** ranked by `volume + retries + long-tail + interventions + unreviewed`

**Promotion gate (unchanged from `LongHoriZen/ROADMAP.md`):** No policy leaves shadow/advisory mode for a task class until paired controlled trials in the separate LongHoriZen repository reach at least **30 independent pairs across 2+ source groups**, **0 new critical errors**, **95% CI acceptance lower bound > -2 percentage points**, and **>= 10% lower measured tokens per accepted objective**.

---

## 4. Legacy CLI & UI Reference

All commands below also accept the transitional alias `entomatica ento-zon <subcommand>`. For new setups, prefer `entomatica measure` ([docs/measurement.md](measurement.md)) and the **Ento-zon** v2 add-on ([docs/addons.md](addons.md)).

```bash
# Workspace toggle & status (legacy)
entomatica horizon status --json
entomatica horizon toggle --on --json
entomatica horizon toggle --off --json

# Backfill existing settled tasks on this board idempotently
entomatica horizon backfill --json

# Read GitHub's check results for tasks finished in the last 14 days
entomatica horizon checks --json

# Zero-LLM routing advice & live active-task control signals
entomatica horizon advise --task 21 --json
entomatica horizon advise --prompt-file prompt.txt --json
entomatica horizon control --json

# Closed-loop methodology insights (this workspace or all workspaces)
entomatica horizon insights --json
entomatica horizon insights --all-projects --json
```
