//! Pure, zero-I/O, zero-float Long-Horizon control and model-routing algorithm (`horizon-control-v1`).
//!
//! Grounded directly in the empirical LongHoriZen studies (`Card-Study.md`, `DELIVERY-STUDY.md`,
//! `Research-Hub.md`, `ROADMAP.md`):
//! - Deterministic local checks come before paid model calls (`LocalDeterministicFirst`).
//! - Pre-execution classification uses only prompt-time inputs (zero post-hoc feature leakage).
//! - 72% of delegated tasks finish in 1 turn vs 22% of monolithic roots; 80% of all turns come
//!   from the 4+-turn long tail (`LONG_TAIL_TURN_THRESHOLD = 4`).
//! - Blind retries on an unchanged defect burn tokens without fixing the contract
//!   (`MAX_SAME_DEFECT_RETRIES = 1`, cause-based escalation ladder).
//! - Model selection minimizes integer Expected Cost Through Acceptance (ECTA) subject to
//!   Laplace quality floor `(passed + 1) / (starts + 2) >= 0.70`, `starts >= 5`, and live
//!   provider capacity headroom (`remaining_pct > 5`).
//! - Never calls any model or provider automatically; all decisions are advisory/shadow-logged.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Normalized pre-execution classification bucket (decoupled from external crates).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BucketSpec {
    pub family: String,
    pub operation: String,
    pub complexity: u8,
    pub difficulty: u8,
    pub role: String,
    pub sources: String,
}

impl BucketSpec {
    #[must_use]
    pub fn bucket_key(&self) -> String {
        format!("{}/{}/{}", self.family, self.complexity, self.difficulty)
    }

    #[must_use]
    pub fn scope_key(&self) -> String {
        format!("{}/{}/{}", self.operation, self.role, self.sources)
    }
}

/// Policy identifier recorded on every shadow prediction and telemetry record.
pub const ALGO_POLICY: &str = "horizon-control-v1";
/// Minimum independent starts required before a setting is eligible for recommendation.
pub const MIN_STARTS: u64 = 5;
/// Laplace pass floor in basis points (`7_000` = 70.00%).
pub const MIN_PASS_BPS: u32 = 7_000;
/// Capacity reserve floor in whole percent (`<= 5%` remaining holds that provider).
pub const CAPACITY_RESERVE_PCT: u8 = 5;
/// Turn count marking the empirical long-tail checkpoint threshold (`Card-Study.md`).
pub const LONG_TAIL_TURN_THRESHOLD: u64 = 4;
/// Turn budget for atomic / delegated tasks before requesting a structured checkpoint.
pub const ATOMIC_TURN_BUDGET: u64 = 2;
/// Maximum blind retries on an unchanged defect before circuit-breaking to spec inspection.
pub const MAX_SAME_DEFECT_RETRIES: u32 = 1;
/// Number of human needs-input pauses suggesting brief ambiguity before tier escalation.
pub const HUMAN_INTERVENTION_SPEC_THRESHOLD: u32 = 2;
/// Maximum basis points (`100.00%`).
pub const BPS_SCALE: u32 = 10_000;
/// Attention penalty weight in basis points per unit human-intervention rate (`1_000` = +10%).
pub const ATTENTION_PENALTY_BPS: u32 = 1_000;

const _: () = assert!(MIN_STARTS >= 1);
const _: () = assert!(MIN_PASS_BPS > 0 && MIN_PASS_BPS <= BPS_SCALE);
const _: () = assert!(CAPACITY_RESERVE_PCT < 100);
const _: () = assert!(ATOMIC_TURN_BUDGET < LONG_TAIL_TURN_THRESHOLD);
const _: () = assert!(BPS_SCALE == 10_000);

/// Horizon execution shape predicted strictly from pre-execution inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HorizonClass {
    /// Bounded single-turn or tightly scoped delegated execution.
    Atomic,
    /// Multi-turn single-objective task with explicit acceptance scope.
    BoundedMulti,
    /// High-complexity, multi-part, cross-source, or coordinator workload prone to 4+ turns.
    LongHorizon,
    /// Irreversible, external, billing, deletion, or release action requiring manual control.
    Consequential,
}

impl HorizonClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Atomic => "atomic",
            Self::BoundedMulti => "bounded_multi",
            Self::LongHorizon => "long_horizon",
            Self::Consequential => "consequential",
        }
    }
}

/// Recommended queueing & execution posture for a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueStrategy {
    /// Compute locally or batch homogeneous items before calling any model.
    LocalDeterministicFirst,
    /// Run directly as a bounded single-worker card.
    StandaloneDirect,
    /// Run a coordinator with structured checkpoints and bounded 1-turn delegated subtasks.
    DecomposeCoordinator,
    /// Hold for explicit human review/selection because action is consequential.
    ManualGate,
}

impl QueueStrategy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalDeterministicFirst => "local_deterministic_first",
            Self::StandaloneDirect => "standalone_direct",
            Self::DecomposeCoordinator => "decompose_coordinator",
            Self::ManualGate => "manual_gate",
        }
    }
}

/// Evidence provenance tier backing a routing suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceTier {
    /// Exact 6-tuple `(family, C, D, operation, role, sources)`.
    ExactScope,
    /// Matching `(family, C, D)` bucket across operations/roles.
    FamilyBucket,
    /// Distance-1 `(C, D)` neighbor prior (advisory only; discounted confidence).
    NeighborPrior,
    /// Insufficient or held evidence; router abstains honestly.
    Abstain,
}

/// Deterministic cause category for retry/escalation decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EscalationCause {
    /// Prompt or acceptance criteria are underspecified or caused repeated clarifications.
    MissingSpec,
    /// Usage limit, host interruption, or environment failure (retry same tier elsewhere).
    EnvironmentOrLimit,
    /// Check or formatting failure on first attempt (retry same tier with concrete diagnosis).
    ExecutionOrCheckFailure,
    /// Clean spec with genuine reasoning/join boundary miss (step up one tier).
    ReasoningBoundary,
    /// Repeated identical failure (circuit-break to human review or deterministic check).
    RepeatedSameDefect,
}

/// Live deterministic control directive for an active or review card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlSignal {
    /// Within turn, retry, and intervention budgets.
    Nominal,
    /// Turn budget crossed: capture structured checkpoint (`progress`, `constraints`, `verified`, `next_step`).
    CheckpointDue,
    /// Ambiguity or repeated clarifications/check failures: tighten brief/example before buying higher effort.
    TightenSpecFirst,
    /// Clean spec + single failure: step up one effort/model tier.
    EscalateTier,
    /// Repeated failures or runaway turn tail: pause retries and inspect/decompose.
    CircuitBreak,
    /// Provider hit rate limit: move same tier to an alternate account/provider with headroom.
    SwitchCapacity,
}

impl ControlSignal {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::CheckpointDue => "checkpoint_due",
            Self::TightenSpecFirst => "tighten_spec_first",
            Self::EscalateTier => "escalate_tier",
            Self::CircuitBreak => "circuit_break",
            Self::SwitchCapacity => "switch_capacity",
        }
    }
}

/// Anonymized structural features extracted strictly before execution (zero raw prompt text).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptShape {
    /// Coarse word-count bucket: `0` (<40), `1` (40..149), `2` (150..399), `3` (400+).
    pub word_bucket: u8,
    /// Count of explicit multi-step / wave / phase / numbered list cues.
    pub step_cues: u16,
    /// Whether the prompt mentions checkable acceptance criteria / tests / expected outputs.
    pub has_acceptance_cue: bool,
    /// Whether the prompt reconciles multiple files, repos, sources, or schemas.
    pub has_multi_source_cue: bool,
    /// Whether the prompt matches a deterministic local arithmetic/check pattern.
    pub has_deterministic_math_cue: bool,
    /// Whether the prompt names consequential external/irreversible operations.
    pub has_consequential_cue: bool,
    /// Whether this task is a delegated child of a parent task.
    pub has_parent: bool,
    /// Number of explicit prerequisite dependencies (`needs`).
    pub depends_on_count: u16,
}

/// Horizon profile derived deterministically from pre-execution classification + shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HorizonProfile {
    pub horizon_class: HorizonClass,
    pub queue_strategy: QueueStrategy,
    pub checkpoint_turn_budget: u64,
    pub max_same_defect_retries: u32,
    pub recommended_role: &'static str,
    pub rationale: &'static str,
}

/// Aggregated evidence for one `(provider, model, effort)` candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateEvidence {
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub starts: u64,
    pub passed: u64,
    pub first_call_tokens: Option<u64>,
    pub mean_followup_tokens: Option<u64>,
    pub tokens_per_accept: Option<u64>,
    pub intervention_rate_bps: u32,
    pub retry_rate_bps: u32,
    pub hold: Option<String>,
}

/// Live provider headroom snapshot from Entomatica's `usage` & `limits` stores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderHeadroom {
    pub provider: String,
    /// Lowest remaining percentage across active windows (`0..=100`), if known.
    pub remaining_pct: Option<u8>,
    /// True when every signed-in account for this provider is currently rate-limited.
    pub capped: bool,
    /// True when at least one sign-in is configured/available.
    pub available: bool,
}

/// Evaluated routing alternative returned alongside the top pick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoredCandidate {
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub starts: u64,
    pub passed: u64,
    pub estimated_pass_bps: u32,
    pub ecta_tokens: Option<u64>,
    pub eligible: bool,
    pub hold_reason: Option<String>,
}

/// Full deterministic shadow-mode routing and control advice for one task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDecision {
    pub policy: String,
    pub bucket_key: String,
    pub horizon_class: HorizonClass,
    pub queue_strategy: QueueStrategy,
    pub checkpoint_turn_budget: u64,
    pub max_same_defect_retries: u32,
    pub evidence_tier: EvidenceTier,
    pub recommended_provider: Option<String>,
    pub recommended_model: Option<String>,
    pub recommended_effort: Option<String>,
    pub expected_pass_bps: Option<u32>,
    pub expected_ecta_tokens: Option<u64>,
    pub confidence_bps: u32,
    pub hold_reason: Option<String>,
    pub rationale: String,
    pub alternatives: Vec<ScoredCandidate>,
}

/// Live execution metrics for an active or review card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveTaskMetrics {
    pub task_id: u32,
    pub state: String,
    pub horizon_class: HorizonClass,
    pub checkpoint_turn_budget: u64,
    pub attempts: u32,
    pub turns: u64,
    pub human_interventions: u32,
    pub checks_failed: u32,
    pub checks_passed: u32,
    pub limit_hits: u32,
    pub currently_limited: bool,
    pub child_count: u32,
    pub active_seconds: u64,
}

/// Deterministic live control output for one card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlDirective {
    pub task_id: u32,
    pub signal: ControlSignal,
    pub checkpoint_due: bool,
    pub escalation_cause: Option<EscalationCause>,
    pub action: String,
    pub reason: String,
}

/// One anonymized passive telemetry episode recorded for methodology & calibration analysis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryEpisode {
    pub schema_version: u32,
    pub event_kind: String,
    pub project_hash: String,
    pub task_id: u32,
    pub recorded_at_secs: u64,
    pub family: String,
    pub operation: String,
    pub complexity: u8,
    pub difficulty: u8,
    pub role: String,
    pub sources: String,
    pub horizon_class: HorizonClass,
    pub queue_strategy: QueueStrategy,
    pub word_bucket: u8,
    pub has_acceptance_cue: bool,
    pub has_parent: bool,
    pub child_count: u32,
    pub distinct_child_providers: u32,
    pub provider: String,
    pub requested_model: Option<String>,
    pub served_model: Option<String>,
    pub effort: Option<String>,
    pub attempts: u32,
    pub model_switches: u32,
    pub effort_escalations: u32,
    pub provider_switches: u32,
    pub limit_hits: u32,
    pub human_interventions: u32,
    pub turns: u64,
    pub queue_wait_secs: Option<u64>,
    pub active_secs: Option<u64>,
    pub elapsed_secs: Option<u64>,
    pub tokens_total: Option<u64>,
    pub tokens_fresh: Option<u64>,
    pub quota_delta_bps: Option<i32>,
    pub checks_passed: u32,
    pub checks_failed: u32,
    pub files_changed: Option<u32>,
    pub insertions: Option<u64>,
    pub deletions: Option<u64>,
    pub resolution: String,
    pub verdict: Option<String>,
    pub interrupted: bool,
    pub checkpoint_turn_budget: u64,
    pub over_turn_budget: bool,
    pub predicted_model: Option<String>,
    pub predicted_effort: Option<String>,
    pub predicted_pass_bps: Option<u32>,
    pub predicted_hold_reason: Option<String>,
    pub matched_recommendation: Option<bool>,
}

/// Per `(provider, model, effort)` observed performance row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelScoreRow {
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub episodes: u64,
    pub passes: u64,
    pub misses: u64,
    pub unreviewed: u64,
    pub metered: u64,
    pub mean_turns_tenths: u64,
    pub mean_interventions_tenths: u64,
    pub mean_active_secs: Option<u64>,
    pub mean_tokens: Option<u64>,
    pub retry_rate_bps: u32,
}

/// Prioritized evidence gap telling operators which task class needs controlled data next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceGap {
    pub bucket_key: String,
    pub episodes: u64,
    pub unreviewed: u64,
    pub retried: u64,
    pub long_tail_episodes: u64,
    pub interventions: u64,
    pub priority_score: u64,
    pub next_step: String,
}

/// Closed-loop passive calibration & methodology insights.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MethodologyInsights {
    pub policy: String,
    pub total_episodes: u64,
    pub settled_episodes: u64,
    pub metered_episodes: u64,
    pub verdict_episodes: u64,
    pub passes: u64,
    pub misses: u64,
    pub turn_1_count: u64,
    pub turn_2_3_count: u64,
    pub turn_4_plus_count: u64,
    pub tail_turn_share_bps: u32,
    pub delegated_1turn_bps: Option<u32>,
    pub monolithic_1turn_bps: Option<u32>,
    pub retry_rate_bps: u32,
    pub escalation_rate_bps: u32,
    pub limit_hit_rate_bps: u32,
    pub intervention_rate_bps: u32,
    pub retry_token_share_bps: Option<u32>,
    pub median_queue_wait_secs: Option<u64>,
    pub shadow_predictions: u64,
    pub shadow_matched: u64,
    pub shadow_match_pass_bps: Option<u32>,
    pub shadow_override_pass_bps: Option<u32>,
    /// Fixed-point Brier score in millionths (`250_000` = `0.250000`, constant 50% baseline).
    pub brier_score_micro: Option<u64>,
    pub model_scorecard: Vec<ModelScoreRow>,
    pub top_evidence_gaps: Vec<EvidenceGap>,
}

/// Exact integer Laplace pass estimate in basis points: `round((passed + 1) * 10_000 / (starts + 2))`.
#[must_use]
pub const fn laplace_pass_bps(passed: u64, starts: u64) -> u32 {
    let clamped_passed = if passed > starts { starts } else { passed };
    let num = (clamped_passed as u128)
        .saturating_add(1)
        .saturating_mul(BPS_SCALE as u128);
    let den = (starts as u128).saturating_add(2);
    let rounded = num.saturating_add(den / 2) / den;
    if rounded > BPS_SCALE as u128 {
        BPS_SCALE
    } else {
        rounded as u32
    }
}

/// Exact integer Laplace quality floor test (`(passed + 1) * 10_000 >= MIN_PASS_BPS * (starts + 2)`).
#[must_use]
pub const fn meets_quality_floor(passed: u64, starts: u64) -> bool {
    let clamped_passed = if passed > starts { starts } else { passed };
    let lhs = (clamped_passed as u128)
        .saturating_add(1)
        .saturating_mul(BPS_SCALE as u128);
    let rhs = (starts as u128)
        .saturating_add(2)
        .saturating_mul(MIN_PASS_BPS as u128);
    lhs >= rhs
}

/// Exact integer percentage in basis points (`0..=10_000`).
#[must_use]
pub const fn ratio_bps(num: u64, den: u64) -> u32 {
    if den == 0 {
        return 0;
    }
    let clamped = if num > den { den } else { num };
    let scaled = (clamped as u128).saturating_mul(BPS_SCALE as u128);
    let den128 = den as u128;
    let rounded = scaled.saturating_add(den128 / 2) / den128;
    if rounded > BPS_SCALE as u128 {
        BPS_SCALE
    } else {
        rounded as u32
    }
}

/// Exact integer Expected Cost Through Acceptance (ECTA) with human-attention overhead weighting.
///
/// `ECTA = base_tokens + round(miss_rate_bps * followup_tokens / 10_000) + attention_penalty`
#[must_use]
pub const fn expected_cost_through_acceptance(
    first_call_tokens: u64,
    miss_rate_bps: u32,
    followup_tokens: u64,
    intervention_rate_bps: u32,
) -> u64 {
    let miss_clamped = if miss_rate_bps > BPS_SCALE {
        BPS_SCALE
    } else {
        miss_rate_bps
    };
    let int_clamped = if intervention_rate_bps > BPS_SCALE {
        BPS_SCALE
    } else {
        intervention_rate_bps
    };
    let expected_repair = ((miss_clamped as u128)
        .saturating_mul(followup_tokens as u128)
        .saturating_add((BPS_SCALE / 2) as u128))
        / (BPS_SCALE as u128);
    let base_path = (first_call_tokens as u128).saturating_add(expected_repair);
    // Attention penalty: up to +10% (`ATTENTION_PENALTY_BPS`) scaled by intervention rate.
    let penalty_bps = ((int_clamped as u128).saturating_mul(ATTENTION_PENALTY_BPS as u128)
        .saturating_add((BPS_SCALE / 2) as u128))
        / (BPS_SCALE as u128);
    let attention_penalty = (base_path
        .saturating_mul(penalty_bps)
        .saturating_add((BPS_SCALE / 2) as u128))
        / (BPS_SCALE as u128);
    let total = base_path.saturating_add(attention_penalty);
    if total > u64::MAX as u128 {
        u64::MAX
    } else {
        total as u64
    }
}

/// Extracts pre-execution structural cues from a prompt in a single linear pass (zero regex).
#[must_use]
pub fn classify_prompt_shape(
    prompt: &str,
    has_parent: bool,
    depends_on_count: u16,
) -> PromptShape {
    let words = prompt.split_whitespace().count();
    let word_bucket = if words < 40 {
        0
    } else if words < 150 {
        1
    } else if words < 400 {
        2
    } else {
        3
    };

    let lower = prompt.to_ascii_lowercase();
    let mut step_cues: u16 = 0;
    for line in lower.lines() {
        let trimmed = line.trim_start();
        let numbered = trimmed
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_digit())
            && (trimmed.contains(". ") || trimmed.contains(") "));
        let bulleted = trimmed.starts_with("- ") || trimmed.starts_with("* ");
        if numbered || bulleted {
            step_cues = step_cues.saturating_add(1);
        }
    }
    for kw in ["wave ", "phase ", "stage ", "milestone ", "step "] {
        if lower.contains(kw) {
            step_cues = step_cues.saturating_add(1);
        }
    }

    let has_acceptance_cue = contains_any(
        &lower,
        &[
            "acceptance",
            "expected",
            "verify",
            "assert",
            "test passes",
            "must pass",
            "criteria",
            "pass condition",
            "cargo test",
            "npm test",
            "pytest",
            "unittest",
        ],
    );

    let has_multi_source_cue = contains_any(
        &lower,
        &[
            "across ",
            "reconcile",
            "both repos",
            "multiple ",
            "join ",
            "cross-repo",
            "cross-project",
            "integrate",
            "migration",
            "end-to-end",
            "worktree",
            "swarm",
        ],
    );

    let has_deterministic_math_cue = (lower.contains("initial x=") && lower.contains("each tick"))
        || (lower.contains("records,") && lower.contains("missing") && lower.contains("present"))
        || contains_any(
            &lower,
            &[
                "how many are present",
                "count how many",
                "sum of ",
                "remaining count",
                "tick positions",
                "interval overlap",
            ],
        );

    let has_consequential_cue = contains_any(
        &lower,
        &[
            "delete production",
            "drop table",
            "force push",
            "force-push",
            "publish to marketplace",
            "send email",
            "charge ",
            "billing",
            "rotate secret",
            "uninstall ",
            "destroy ",
            "irreversible",
        ],
    );

    PromptShape {
        word_bucket,
        step_cues,
        has_acceptance_cue,
        has_multi_source_cue,
        has_deterministic_math_cue,
        has_consequential_cue,
        has_parent,
        depends_on_count,
    }
}

/// Derives the pre-execution horizon shape and tight-control budget.
#[must_use]
pub fn classify_horizon(bucket: &BucketSpec, shape: &PromptShape) -> HorizonProfile {
    if shape.has_consequential_cue {
        return HorizonProfile {
            horizon_class: HorizonClass::Consequential,
            queue_strategy: QueueStrategy::ManualGate,
            checkpoint_turn_budget: ATOMIC_TURN_BUDGET,
            max_same_defect_retries: 0,
            recommended_role: "standalone",
            rationale: "Consequential or irreversible scope requires explicit operator approval and manual model choice.",
        };
    }

    let c = bucket.complexity.clamp(1, 5);
    let d = bucket.difficulty.clamp(1, 5);
    let role_is_coord = bucket.role.eq_ignore_ascii_case("coordinator");
    let sources_is_join = bucket.sources.eq_ignore_ascii_case("join");
    let sources_is_single = bucket.sources.eq_ignore_ascii_case("single");

    if shape.has_deterministic_math_cue && c <= 2 && d <= 2 {
        return HorizonProfile {
            horizon_class: HorizonClass::Atomic,
            queue_strategy: QueueStrategy::LocalDeterministicFirst,
            checkpoint_turn_budget: ATOMIC_TURN_BUDGET,
            max_same_defect_retries: MAX_SAME_DEFECT_RETRIES,
            recommended_role: if shape.has_parent { "delegated" } else { "standalone" },
            rationale: "Structured count/arithmetic checks succeed deterministically at zero model tokens (Card-Study & Delivery-Study).",
        };
    }

    let is_long = c >= 3
        || d >= 3
        || role_is_coord
        || shape.step_cues >= 3
        || shape.depends_on_count >= 2
        || (sources_is_join && (c >= 2 || shape.has_multi_source_cue));

    if is_long && !shape.has_parent {
        return HorizonProfile {
            horizon_class: HorizonClass::LongHorizon,
            queue_strategy: QueueStrategy::DecomposeCoordinator,
            checkpoint_turn_budget: LONG_TAIL_TURN_THRESHOLD,
            max_same_defect_retries: MAX_SAME_DEFECT_RETRIES,
            recommended_role: "coordinator",
            rationale: "High complexity, cross-source reconciliation, or multi-step scope sits in the 4+-turn tail; decompose into bounded 1-turn subtasks with structured checkpoints.",
        };
    }

    if shape.has_parent && c <= 2 && d <= 2 && !sources_is_join {
        return HorizonProfile {
            horizon_class: HorizonClass::Atomic,
            queue_strategy: QueueStrategy::StandaloneDirect,
            checkpoint_turn_budget: ATOMIC_TURN_BUDGET,
            max_same_defect_retries: MAX_SAME_DEFECT_RETRIES,
            recommended_role: "delegated",
            rationale: "Bounded delegated subtask; 72% of scoped delegated cards finish in 1 turn.",
        };
    }

    if c <= 1 && d <= 2 && sources_is_single && !shape.has_multi_source_cue {
        return HorizonProfile {
            horizon_class: HorizonClass::Atomic,
            queue_strategy: QueueStrategy::StandaloneDirect,
            checkpoint_turn_budget: ATOMIC_TURN_BUDGET,
            max_same_defect_retries: MAX_SAME_DEFECT_RETRIES,
            recommended_role: if shape.has_parent { "delegated" } else { "standalone" },
            rationale: "Single-source, low-complexity job suitable for a fast direct run.",
        };
    }

    HorizonProfile {
        horizon_class: if is_long {
            HorizonClass::LongHorizon
        } else {
            HorizonClass::BoundedMulti
        },
        queue_strategy: QueueStrategy::StandaloneDirect,
        checkpoint_turn_budget: LONG_TAIL_TURN_THRESHOLD,
        max_same_defect_retries: MAX_SAME_DEFECT_RETRIES,
        recommended_role: if shape.has_parent {
            "delegated"
        } else {
            "standalone"
        },
        rationale: "Bounded multi-turn task; checkpoint at turn 4 and fix spec/contract gaps before escalating effort.",
    }
}

/// Evaluates candidate evidence and live provider headroom to produce a shadow-mode `RouteDecision`.
#[must_use]
pub fn route_task(
    bucket: &BucketSpec,
    shape: &PromptShape,
    exact_candidates: &[CandidateEvidence],
    family_candidates: &[CandidateEvidence],
    neighbor_candidates: &[CandidateEvidence],
    headroom: &[ProviderHeadroom],
) -> RouteDecision {
    let profile = classify_horizon(bucket, shape);
    let bucket_key = bucket.bucket_key();

    if profile.horizon_class == HorizonClass::Consequential {
        return RouteDecision {
            policy: ALGO_POLICY.to_string(),
            bucket_key,
            horizon_class: profile.horizon_class,
            queue_strategy: profile.queue_strategy,
            checkpoint_turn_budget: profile.checkpoint_turn_budget,
            max_same_defect_retries: profile.max_same_defect_retries,
            evidence_tier: EvidenceTier::Abstain,
            recommended_provider: None,
            recommended_model: None,
            recommended_effort: None,
            expected_pass_bps: None,
            expected_ecta_tokens: None,
            confidence_bps: 0,
            hold_reason: Some("manual_decision".to_string()),
            rationale: profile.rationale.to_string(),
            alternatives: Vec::new(),
        };
    }

    if profile.queue_strategy == QueueStrategy::LocalDeterministicFirst {
        return RouteDecision {
            policy: ALGO_POLICY.to_string(),
            bucket_key,
            horizon_class: profile.horizon_class,
            queue_strategy: profile.queue_strategy,
            checkpoint_turn_budget: profile.checkpoint_turn_budget,
            max_same_defect_retries: profile.max_same_defect_retries,
            evidence_tier: EvidenceTier::Abstain,
            recommended_provider: None,
            recommended_model: None,
            recommended_effort: None,
            expected_pass_bps: Some(BPS_SCALE),
            expected_ecta_tokens: Some(0),
            confidence_bps: 9_000,
            hold_reason: Some("deterministic_local_first".to_string()),
            rationale: profile.rationale.to_string(),
            alternatives: Vec::new(),
        };
    }

    let tiers: [(EvidenceTier, &[CandidateEvidence], u32); 3] = [
        (EvidenceTier::ExactScope, exact_candidates, BPS_SCALE),
        (EvidenceTier::FamilyBucket, family_candidates, 8_000),
        (EvidenceTier::NeighborPrior, neighbor_candidates, 5_500),
    ];

    let mut fallback_scored: Vec<ScoredCandidate> = Vec::new();
    let mut fallback_hold: Option<String> = None;

    for (tier, cands, tier_weight_bps) in tiers {
        if cands.is_empty() {
            continue;
        }
        let scored = score_candidates(cands, headroom);
        if let Some(best) = scored.iter().find(|c| c.eligible) {
            let sample_conf = sample_confidence_bps(best.starts);
            let confidence_bps = (((sample_conf as u128)
                .saturating_mul(tier_weight_bps as u128)
                .saturating_add((BPS_SCALE / 2) as u128))
                / (BPS_SCALE as u128)) as u32;
            let tier_note = match tier {
                EvidenceTier::ExactScope => "Exact scope evidence",
                EvidenceTier::FamilyBucket => "Family/score bucket evidence",
                EvidenceTier::NeighborPrior => "Distance-1 neighbor prior (advisory)",
                EvidenceTier::Abstain => "No evidence",
            };
            return RouteDecision {
                policy: ALGO_POLICY.to_string(),
                bucket_key,
                horizon_class: profile.horizon_class,
                queue_strategy: profile.queue_strategy,
                checkpoint_turn_budget: profile.checkpoint_turn_budget,
                max_same_defect_retries: profile.max_same_defect_retries,
                evidence_tier: tier,
                recommended_provider: Some(best.provider.clone()),
                recommended_model: Some(best.model.clone()),
                recommended_effort: Some(best.effort.clone()),
                expected_pass_bps: Some(best.estimated_pass_bps),
                expected_ecta_tokens: best.ecta_tokens,
                confidence_bps,
                hold_reason: None,
                rationale: format!(
                    "{tier_note}: {} {} meets >=70% quality floor ({}/{} passed) with lowest expected cost through acceptance. {}",
                    best.model, best.effort, best.passed, best.starts, profile.rationale
                ),
                alternatives: scored,
            };
        }
        if fallback_scored.is_empty() {
            fallback_hold = dominant_hold_reason(&scored);
            fallback_scored = scored;
        }
    }

    let hold = fallback_hold.unwrap_or_else(|| "sparse_evidence".to_string());
    RouteDecision {
        policy: ALGO_POLICY.to_string(),
        bucket_key,
        horizon_class: profile.horizon_class,
        queue_strategy: profile.queue_strategy,
        checkpoint_turn_budget: profile.checkpoint_turn_budget,
        max_same_defect_retries: profile.max_same_defect_retries,
        evidence_tier: EvidenceTier::Abstain,
        recommended_provider: None,
        recommended_model: None,
        recommended_effort: None,
        expected_pass_bps: None,
        expected_ecta_tokens: None,
        confidence_bps: 0,
        hold_reason: Some(hold.clone()),
        rationale: format!(
            "Abstaining ({hold}); accumulating passive metered observations. {}",
            profile.rationale
        ),
        alternatives: fallback_scored,
    }
}

/// Evaluates deterministic live control signals for an active, review, or failed task.
#[must_use]
pub fn evaluate_active_control(m: &ActiveTaskMetrics) -> ControlDirective {
    if m.currently_limited {
        return ControlDirective {
            task_id: m.task_id,
            signal: ControlSignal::SwitchCapacity,
            checkpoint_due: false,
            escalation_cause: Some(EscalationCause::EnvironmentOrLimit),
            action: "Keep the same model/effort tier and switch to an account or provider with headroom.".to_string(),
            reason: format!(
                "Task hit a provider usage limit ({} limit hit(s)); do not treat capacity stops as quality failures.",
                m.limit_hits.max(1)
            ),
        };
    }

    let checkpoint_due = m.turns >= m.checkpoint_turn_budget && m.checkpoint_turn_budget > 0;

    if m.attempts >= 3 || m.checks_failed >= 3 {
        return ControlDirective {
            task_id: m.task_id,
            signal: ControlSignal::CircuitBreak,
            checkpoint_due,
            escalation_cause: Some(EscalationCause::RepeatedSameDefect),
            action: "Stop blind retries. Inspect the failing contract/diff, add a deterministic check, or decompose into smaller subtasks.".to_string(),
            reason: format!(
                "{} attempts and {} failed check runs; repeated retries without changing the contract waste tokens.",
                m.attempts, m.checks_failed
            ),
        };
    }

    if m.human_interventions >= HUMAN_INTERVENTION_SPEC_THRESHOLD
        || (m.checks_failed >= 2 && m.checks_passed == 0)
    {
        return ControlDirective {
            task_id: m.task_id,
            signal: ControlSignal::TightenSpecFirst,
            checkpoint_due,
            escalation_cause: Some(EscalationCause::MissingSpec),
            action: "Add one concrete typed example and explicit acceptance check before increasing model effort.".to_string(),
            reason: format!(
                "{} clarification pauses and {} failed check runs indicate contract ambiguity rather than raw model capacity.",
                m.human_interventions, m.checks_failed
            ),
        };
    }

    if m.state == "failed" && m.attempts <= 2 && m.checks_failed <= 1 {
        return ControlDirective {
            task_id: m.task_id,
            signal: ControlSignal::EscalateTier,
            checkpoint_due,
            escalation_cause: Some(EscalationCause::ReasoningBoundary),
            action: "Attach the concrete failing diagnosis and step up one effort or model tier.".to_string(),
            reason: "Single failure with clean spec; escalate one tier with diagnosis rather than repeating unchanged.".to_string(),
        };
    }

    if checkpoint_due {
        let extra = if m.horizon_class == HorizonClass::LongHorizon && m.child_count == 0 {
            " Consider splitting remaining independent slices into delegated 1-turn subtasks."
        } else {
            ""
        };
        return ControlDirective {
            task_id: m.task_id,
            signal: ControlSignal::CheckpointDue,
            checkpoint_due: true,
            escalation_cause: None,
            action: format!(
                "Write a compact checkpoint (progress, constraints, verified checks, next step) before continuing or handing off.{extra}"
            ),
            reason: format!(
                "Reached {} turns (budget: {} for {}); checkpoints preserve constraints while trimming stale context.",
                m.turns,
                m.checkpoint_turn_budget,
                m.horizon_class.as_str()
            ),
        };
    }

    ControlDirective {
        task_id: m.task_id,
        signal: ControlSignal::Nominal,
        checkpoint_due: false,
        escalation_cause: None,
        action: "Continue normally within turn and retry budget.".to_string(),
        reason: format!(
            "{} turn(s), {} attempt(s), {} intervention(s).",
            m.turns, m.attempts, m.human_interventions
        ),
    }
}

/// Aggregates accumulated passive telemetry episodes into closed-loop calibration & methodology insights.
#[must_use]
pub fn compute_insights(episodes: &[TelemetryEpisode]) -> MethodologyInsights {
    let settled: Vec<&TelemetryEpisode> = episodes
        .iter()
        .filter(|e| e.event_kind == "task_settled")
        .collect();

    let mut metered_episodes = 0u64;
    let mut verdict_episodes = 0u64;
    let mut passes = 0u64;
    let mut misses = 0u64;

    let mut turn_1_count = 0u64;
    let mut turn_2_3_count = 0u64;
    let mut turn_4_plus_count = 0u64;
    let mut total_turns = 0u64;
    let mut tail_turns = 0u64;

    let mut delegated_with_turns = 0u64;
    let mut delegated_1turn = 0u64;
    let mut monolithic_with_turns = 0u64;
    let mut monolithic_1turn = 0u64;

    let mut retried_count = 0u64;
    let mut escalated_count = 0u64;
    let mut limit_hit_episodes = 0u64;
    let mut intervention_episodes = 0u64;

    let mut total_tokens_sum = 0u64;
    let mut retried_tokens_sum = 0u64;
    let mut queue_waits: Vec<u64> = Vec::new();

    let mut shadow_predictions = 0u64;
    let mut shadow_matched = 0u64;
    let mut shadow_match_verdicts = 0u64;
    let mut shadow_match_passes = 0u64;
    let mut shadow_override_verdicts = 0u64;
    let mut shadow_override_passes = 0u64;
    let mut brier_sum_micro: u128 = 0;
    let mut brier_count: u64 = 0;

    #[derive(Default)]
    struct ModelAgg {
        episodes: u64,
        passes: u64,
        misses: u64,
        unreviewed: u64,
        metered: u64,
        turns_sum: u64,
        interventions_sum: u64,
        active_sum: u64,
        active_count: u64,
        tokens_sum: u64,
        retried: u64,
    }
    let mut by_model: BTreeMap<(String, String, String), ModelAgg> = BTreeMap::new();

    #[derive(Default)]
    struct GapAgg {
        episodes: u64,
        unreviewed: u64,
        retried: u64,
        long_tail: u64,
        interventions: u64,
    }
    let mut by_bucket: BTreeMap<String, GapAgg> = BTreeMap::new();

    for ep in &settled {
        let is_pass = ep.verdict.as_deref() == Some("pass");
        let is_miss = ep.verdict.as_deref() == Some("fail");
        if ep.tokens_total.is_some() {
            metered_episodes = metered_episodes.saturating_add(1);
        }
        if is_pass {
            verdict_episodes = verdict_episodes.saturating_add(1);
            passes = passes.saturating_add(1);
        } else if is_miss {
            verdict_episodes = verdict_episodes.saturating_add(1);
            misses = misses.saturating_add(1);
        }

        if ep.turns > 0 {
            total_turns = total_turns.saturating_add(ep.turns);
            if ep.turns == 1 {
                turn_1_count = turn_1_count.saturating_add(1);
            } else if ep.turns < LONG_TAIL_TURN_THRESHOLD {
                turn_2_3_count = turn_2_3_count.saturating_add(1);
            } else {
                turn_4_plus_count = turn_4_plus_count.saturating_add(1);
                tail_turns = tail_turns.saturating_add(ep.turns);
            }

            if ep.has_parent || ep.role == "delegated" {
                delegated_with_turns = delegated_with_turns.saturating_add(1);
                if ep.turns == 1 {
                    delegated_1turn = delegated_1turn.saturating_add(1);
                }
            } else {
                monolithic_with_turns = monolithic_with_turns.saturating_add(1);
                if ep.turns == 1 {
                    monolithic_1turn = monolithic_1turn.saturating_add(1);
                }
            }
        }

        let retried = ep.attempts > 1;
        if retried {
            retried_count = retried_count.saturating_add(1);
        }
        if ep.effort_escalations > 0 || ep.model_switches > 0 || ep.provider_switches > 0 {
            escalated_count = escalated_count.saturating_add(1);
        }
        if ep.limit_hits > 0 {
            limit_hit_episodes = limit_hit_episodes.saturating_add(1);
        }
        if ep.human_interventions > 0 {
            intervention_episodes = intervention_episodes.saturating_add(1);
        }

        if let Some(toks) = ep.tokens_total {
            total_tokens_sum = total_tokens_sum.saturating_add(toks);
            if retried {
                retried_tokens_sum = retried_tokens_sum.saturating_add(toks);
            }
        }
        if let Some(wait) = ep.queue_wait_secs {
            queue_waits.push(wait);
        }

        if ep.predicted_model.is_some() {
            shadow_predictions = shadow_predictions.saturating_add(1);
            if ep.matched_recommendation == Some(true) {
                shadow_matched = shadow_matched.saturating_add(1);
                if is_pass || is_miss {
                    shadow_match_verdicts = shadow_match_verdicts.saturating_add(1);
                    if is_pass {
                        shadow_match_passes = shadow_match_passes.saturating_add(1);
                    }
                }
            } else if ep.matched_recommendation == Some(false) && (is_pass || is_miss) {
                shadow_override_verdicts = shadow_override_verdicts.saturating_add(1);
                if is_pass {
                    shadow_override_passes = shadow_override_passes.saturating_add(1);
                }
            }
        }

        if let Some(pred_bps) = ep.predicted_pass_bps {
            if is_pass || is_miss {
                let actual_bps: i64 = if is_pass { BPS_SCALE as i64 } else { 0 };
                let diff = (pred_bps as i64).saturating_sub(actual_bps);
                // diff in [-10_000, 10_000], diff^2 in [0, 100_000_000]; divide by 100 for 10^-6 scale.
                let sq = (diff as i128).saturating_mul(diff as i128).unsigned_abs();
                brier_sum_micro = brier_sum_micro.saturating_add((sq + 50) / 100);
                brier_count = brier_count.saturating_add(1);
            }
        }

        let model_name = ep
            .served_model
            .clone()
            .or_else(|| ep.requested_model.clone())
            .unwrap_or_else(|| "default".to_string());
        let effort_name = ep
            .effort
            .clone()
            .unwrap_or_else(|| "default".to_string());
        let m_entry = by_model
            .entry((ep.provider.clone(), model_name, effort_name))
            .or_default();
        m_entry.episodes = m_entry.episodes.saturating_add(1);
        if is_pass {
            m_entry.passes = m_entry.passes.saturating_add(1);
        } else if is_miss {
            m_entry.misses = m_entry.misses.saturating_add(1);
        } else {
            m_entry.unreviewed = m_entry.unreviewed.saturating_add(1);
        }
        m_entry.turns_sum = m_entry.turns_sum.saturating_add(ep.turns);
        m_entry.interventions_sum = m_entry
            .interventions_sum
            .saturating_add(u64::from(ep.human_interventions));
        if let Some(secs) = ep.active_secs {
            m_entry.active_sum = m_entry.active_sum.saturating_add(secs);
            m_entry.active_count = m_entry.active_count.saturating_add(1);
        }
        if let Some(toks) = ep.tokens_total {
            m_entry.metered = m_entry.metered.saturating_add(1);
            m_entry.tokens_sum = m_entry.tokens_sum.saturating_add(toks);
        }
        if retried {
            m_entry.retried = m_entry.retried.saturating_add(1);
        }

        let bucket_key = format!("{}/{}/{}", ep.family, ep.complexity, ep.difficulty);
        let g = by_bucket.entry(bucket_key).or_default();
        g.episodes = g.episodes.saturating_add(1);
        if !is_pass && !is_miss {
            g.unreviewed = g.unreviewed.saturating_add(1);
        }
        if retried {
            g.retried = g.retried.saturating_add(1);
        }
        if ep.turns >= LONG_TAIL_TURN_THRESHOLD {
            g.long_tail = g.long_tail.saturating_add(1);
        }
        g.interventions = g
            .interventions
            .saturating_add(u64::from(ep.human_interventions));
    }

    let settled_len = settled.len() as u64;
    let median_queue_wait_secs = median_u64(&mut queue_waits);

    let mut model_scorecard: Vec<ModelScoreRow> = by_model
        .into_iter()
        .map(|((provider, model, effort), a)| ModelScoreRow {
            provider,
            model,
            effort,
            episodes: a.episodes,
            passes: a.passes,
            misses: a.misses,
            unreviewed: a.unreviewed,
            metered: a.metered,
            mean_turns_tenths: div_round_u64(a.turns_sum.saturating_mul(10), a.episodes),
            mean_interventions_tenths: div_round_u64(
                a.interventions_sum.saturating_mul(10),
                a.episodes,
            ),
            mean_active_secs: (a.active_count > 0)
                .then(|| div_round_u64(a.active_sum, a.active_count)),
            mean_tokens: (a.metered > 0).then(|| div_round_u64(a.tokens_sum, a.metered)),
            retry_rate_bps: ratio_bps(a.retried, a.episodes),
        })
        .collect();
    model_scorecard.sort_by(|a, b| {
        b.episodes
            .cmp(&a.episodes)
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.model.cmp(&b.model))
    });

    let mut top_evidence_gaps: Vec<EvidenceGap> = by_bucket
        .into_iter()
        .map(|(bucket_key, g)| {
            // Prioritize high-volume, high-retry, high-tail, and unreviewed buckets.
            let priority_score = g
                .episodes
                .saturating_mul(2)
                .saturating_add(g.retried.saturating_mul(5))
                .saturating_add(g.long_tail.saturating_mul(4))
                .saturating_add(g.interventions.saturating_mul(2))
                .saturating_add(g.unreviewed.saturating_mul(3));
            let next_step = if g.unreviewed > 0 && g.unreviewed >= g.episodes / 2 {
                "Grade pending Pass/Miss verdicts on Finish or Merge to unlock routing.".to_string()
            } else if g.retried > 0 {
                "Inspect retry defects and add typed acceptance examples before tier escalation."
                    .to_string()
            } else if g.long_tail > 0 {
                "Enforce turn-4 checkpoints and split independent slices into delegated subtasks."
                    .to_string()
            } else if g.episodes < MIN_STARTS {
                format!(
                    "Collect {} more metered starts to reach the 5-start routing floor.",
                    MIN_STARTS.saturating_sub(g.episodes)
                )
            } else {
                "Ready for paired comparison in LongHoriZen research hub.".to_string()
            };
            EvidenceGap {
                bucket_key,
                episodes: g.episodes,
                unreviewed: g.unreviewed,
                retried: g.retried,
                long_tail_episodes: g.long_tail,
                interventions: g.interventions,
                priority_score,
                next_step,
            }
        })
        .collect();
    top_evidence_gaps.sort_by(|a, b| {
        b.priority_score
            .cmp(&a.priority_score)
            .then_with(|| a.bucket_key.cmp(&b.bucket_key))
    });
    top_evidence_gaps.truncate(8);

    MethodologyInsights {
        policy: ALGO_POLICY.to_string(),
        total_episodes: episodes.len() as u64,
        settled_episodes: settled_len,
        metered_episodes,
        verdict_episodes,
        passes,
        misses,
        turn_1_count,
        turn_2_3_count,
        turn_4_plus_count,
        tail_turn_share_bps: ratio_bps(tail_turns, total_turns),
        delegated_1turn_bps: (delegated_with_turns > 0)
            .then(|| ratio_bps(delegated_1turn, delegated_with_turns)),
        monolithic_1turn_bps: (monolithic_with_turns > 0)
            .then(|| ratio_bps(monolithic_1turn, monolithic_with_turns)),
        retry_rate_bps: ratio_bps(retried_count, settled_len),
        escalation_rate_bps: ratio_bps(escalated_count, settled_len),
        limit_hit_rate_bps: ratio_bps(limit_hit_episodes, settled_len),
        intervention_rate_bps: ratio_bps(intervention_episodes, settled_len),
        retry_token_share_bps: (total_tokens_sum > 0)
            .then(|| ratio_bps(retried_tokens_sum, total_tokens_sum)),
        median_queue_wait_secs,
        shadow_predictions,
        shadow_matched,
        shadow_match_pass_bps: (shadow_match_verdicts > 0)
            .then(|| ratio_bps(shadow_match_passes, shadow_match_verdicts)),
        shadow_override_pass_bps: (shadow_override_verdicts > 0)
            .then(|| ratio_bps(shadow_override_passes, shadow_override_verdicts)),
        brier_score_micro: (brier_count > 0).then(|| {
            let avg = brier_sum_micro.saturating_add((brier_count as u128) / 2)
                / (brier_count as u128);
            u64::try_from(avg).unwrap_or(u64::MAX)
        }),
        model_scorecard,
        top_evidence_gaps,
    }
}

/// Infer canonical provider name from a normalized model string when not explicitly present.
#[must_use]
pub fn infer_provider_from_model(model: &str) -> &'static str {
    let m = model.trim().to_ascii_lowercase();
    if m.contains("claude") || m.contains("opus") || m.contains("sonnet") || m.contains("haiku") || m.contains("fable") {
        "claude"
    } else if m.contains("gemini") || m.contains("neon") || m.contains("helium") || m.contains("hydrogen") || m.contains("carbon") {
        "antigravity"
    } else if m.contains("grok") {
        "grok"
    } else if m.contains("gpt") || m.contains("codex") || m.contains("luna") || m.contains("terra") || m.contains("sol") || m.contains("astra") || m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4") {
        "codex"
    } else {
        "unknown"
    }
}

/// Returns distance-1 complexity/difficulty neighbor keys for a bucket (`family/C/D`).
#[must_use]
pub fn neighbor_bucket_keys(family: &str, complexity: u8, difficulty: u8) -> Vec<String> {
    let f = family.trim();
    let mut keys = Vec::with_capacity(4);
    if complexity > 1 {
        keys.push(format!("{f}/{}/{}", complexity - 1, difficulty));
    }
    if complexity < 5 {
        keys.push(format!("{f}/{}/{}", complexity + 1, difficulty));
    }
    if difficulty > 1 {
        keys.push(format!("{f}/{}/{}", complexity, difficulty - 1));
    }
    if difficulty < 5 {
        keys.push(format!("{f}/{}/{}", complexity, difficulty + 1));
    }
    keys
}

/// Returns whether an operation commonly involves cross-source validation or diagnosis.
#[must_use]
pub fn operation_is_analytical(op: &str) -> bool {
    matches!(
        op.trim().to_ascii_lowercase().as_str(),
        "validate" | "diagnose" | "critique"
    )
}

fn score_candidates(
    candidates: &[CandidateEvidence],
    headroom: &[ProviderHeadroom],
) -> Vec<ScoredCandidate> {
    let mut scored: Vec<ScoredCandidate> = candidates
        .iter()
        .map(|c| {
            let pass_bps = laplace_pass_bps(c.passed, c.starts);
            let miss_bps = BPS_SCALE.saturating_sub(pass_bps);
            let ecta = match (c.tokens_per_accept, c.first_call_tokens) {
                (Some(tpa), _) if c.intervention_rate_bps == 0 => Some(tpa),
                (Some(tpa), None) => Some(expected_cost_through_acceptance(
                    tpa,
                    0,
                    0,
                    c.intervention_rate_bps,
                )),
                (_, Some(first)) => Some(expected_cost_through_acceptance(
                    first,
                    miss_bps,
                    c.mean_followup_tokens.unwrap_or(0),
                    c.intervention_rate_bps,
                )),
                (None, None) => None,
            };

            let cap_hold = provider_capacity_hold(&c.provider, headroom);
            let hold_reason = if let Some(ref h) = c.hold {
                Some(h.clone())
            } else if let Some(ch) = cap_hold {
                Some(ch.to_string())
            } else if c.model.is_empty()
                || c.model == "unknown"
                || c.effort.is_empty()
                || c.effort == "unknown"
            {
                Some("unknown_setting".to_string())
            } else if c.starts < MIN_STARTS {
                Some("sparse_evidence".to_string())
            } else if !meets_quality_floor(c.passed, c.starts) {
                Some("below_quality_floor".to_string())
            } else if ecta.is_none() {
                Some("incomplete_telemetry".to_string())
            } else {
                None
            };

            ScoredCandidate {
                provider: c.provider.clone(),
                model: c.model.clone(),
                effort: c.effort.clone(),
                starts: c.starts,
                passed: c.passed,
                estimated_pass_bps: pass_bps,
                ecta_tokens: ecta,
                eligible: hold_reason.is_none(),
                hold_reason,
            }
        })
        .collect();

    scored.sort_by(|a, b| {
        b.eligible
            .cmp(&a.eligible)
            .then_with(|| a.ecta_tokens.unwrap_or(u64::MAX).cmp(&b.ecta_tokens.unwrap_or(u64::MAX)))
            .then_with(|| b.estimated_pass_bps.cmp(&a.estimated_pass_bps))
            .then_with(|| b.starts.cmp(&a.starts))
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.effort.cmp(&b.effort))
    });
    scored
}

fn provider_capacity_hold(provider: &str, headroom: &[ProviderHeadroom]) -> Option<&'static str> {
    if provider.is_empty() || provider == "unknown" || headroom.is_empty() {
        return None;
    }
    let row = headroom
        .iter()
        .find(|h| h.provider.eq_ignore_ascii_case(provider))?;
    if !row.available {
        return Some("provider_unavailable");
    }
    if row.capped {
        return Some("capacity_reserve");
    }
    if row
        .remaining_pct
        .is_some_and(|rem| rem <= CAPACITY_RESERVE_PCT)
    {
        return Some("capacity_reserve");
    }
    None
}

fn dominant_hold_reason(scored: &[ScoredCandidate]) -> Option<String> {
    for target in [
        "capacity_reserve",
        "below_quality_floor",
        "incomplete_telemetry",
        "sparse_evidence",
    ] {
        if scored
            .iter()
            .any(|c| c.hold_reason.as_deref() == Some(target))
        {
            return Some(target.to_string());
        }
    }
    scored.first().and_then(|c| c.hold_reason.clone())
}

const fn sample_confidence_bps(starts: u64) -> u32 {
    if starts >= 30 {
        9_500
    } else if starts >= 15 {
        8_500
    } else if starts >= 10 {
        7_500
    } else if starts >= MIN_STARTS {
        6_500
    } else {
        3_000
    }
}

const fn div_round_u64(num: u64, den: u64) -> u64 {
    if den == 0 {
        return 0;
    }
    let n = num as u128;
    let d = den as u128;
    let r = n.saturating_add(d / 2) / d;
    if r > u64::MAX as u128 {
        u64::MAX
    } else {
        r as u64
    }
}

fn median_u64(vals: &mut [u64]) -> Option<u64> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_unstable();
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        Some(vals[mid])
    } else {
        let sum = (vals[mid - 1] as u128).saturating_add(vals[mid] as u128);
        Some((sum / 2) as u64)
    }
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn laplace_pass_bps_bounded() {
        let passed: u64 = kani::any();
        let starts: u64 = kani::any();
        let bps = laplace_pass_bps(passed, starts);
        assert!(bps <= BPS_SCALE);
        assert!(bps > 0 || starts == u64::MAX);
    }

    #[kani::proof]
    fn ratio_bps_bounded() {
        let num: u64 = kani::any();
        let den: u64 = kani::any();
        let bps = ratio_bps(num, den);
        assert!(bps <= BPS_SCALE);
        if den == 0 {
            assert_eq!(bps, 0);
        }
    }

    #[kani::proof]
    fn ecta_never_panics_and_monotonic_with_first_tokens() {
        let a: u64 = kani::any();
        let b: u64 = kani::any();
        let miss_bps: u32 = kani::any();
        let followup: u64 = kani::any();
        let int_bps: u32 = kani::any();
        kani::assume(a <= b);
        let ea = expected_cost_through_acceptance(a, miss_bps, followup, int_bps);
        let eb = expected_cost_through_acceptance(b, miss_bps, followup, int_bps);
        assert!(ea <= eb);
    }

    #[kani::proof]
    fn quality_floor_matches_boundary() {
        let passed: u64 = kani::any();
        let starts: u64 = kani::any();
        kani::assume(starts <= 10_000 && passed <= starts);
        let ok = meets_quality_floor(passed, starts);
        let lhs = (passed + 1) * 10_000;
        let rhs = (starts + 2) * (MIN_PASS_BPS as u64);
        assert_eq!(ok, lhs >= rhs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_bucket(
        family: &str,
        operation: &str,
        c: u8,
        d: u8,
        role: &str,
        sources: &str,
    ) -> BucketSpec {
        BucketSpec {
            family: family.to_string(),
            operation: operation.to_string(),
            complexity: c,
            difficulty: d,
            role: role.to_string(),
            sources: sources.to_string(),
        }
    }

    #[test]
    fn laplace_and_ecta_math_is_exact() {
        // 6/7 -> (7)/(9) = 0.7777.. -> 7778 bps, meets >= 7000 floor.
        assert_eq!(laplace_pass_bps(6, 7), 7_778);
        assert!(meets_quality_floor(6, 7));
        // 4/8 -> (5)/(10) = 0.5000 -> fails >= 7000 floor.
        assert_eq!(laplace_pass_bps(4, 8), 5_000);
        assert!(!meets_quality_floor(4, 8));

        // ECTA: 10_000 first + 25% * 20_000 repair = 15_000; with 50% intervention rate (+5%) = 15_750.
        assert_eq!(
            expected_cost_through_acceptance(10_000, 2_500, 20_000, 5_000),
            15_750
        );
        assert_eq!(expected_cost_through_acceptance(12_000, 0, 0, 0), 12_000);
    }

    #[test]
    fn classifies_horizon_shapes_from_pre_execution_inputs() {
        let local_shape = classify_prompt_shape(
            "Of 54 records, 4 are missing. How many are present?",
            false,
            0,
        );
        let val_bucket = make_bucket("validation", "validate", 2, 2, "standalone", "single");
        let p_local = classify_horizon(&val_bucket, &local_shape);
        assert_eq!(p_local.queue_strategy, QueueStrategy::LocalDeterministicFirst);
        assert_eq!(p_local.horizon_class, HorizonClass::Atomic);

        let cons_shape = classify_prompt_shape("Please drop table users in delete production db", false, 0);
        let p_cons = classify_horizon(&val_bucket, &cons_shape);
        assert_eq!(p_cons.horizon_class, HorizonClass::Consequential);
        assert_eq!(p_cons.queue_strategy, QueueStrategy::ManualGate);

        let long_shape = classify_prompt_shape(
            "1. Inspect schema across multiple repos\n2. Reconcile models\n3. Migrate pipeline\n4. Run cargo test",
            false,
            0,
        );
        let long_bucket = make_bucket("build", "transform", 3, 3, "coordinator", "join");
        let p_long = classify_horizon(&long_bucket, &long_shape);
        assert_eq!(p_long.horizon_class, HorizonClass::LongHorizon);
        assert_eq!(p_long.queue_strategy, QueueStrategy::DecomposeCoordinator);
        assert_eq!(p_long.checkpoint_turn_budget, 4);

        let child_shape = classify_prompt_shape("Fix the typo in src/foo.rs and run cargo test", true, 0);
        let child_bucket = make_bucket("build", "transform", 1, 1, "delegated", "single");
        let p_child = classify_horizon(&child_bucket, &child_shape);
        assert_eq!(p_child.horizon_class, HorizonClass::Atomic);
        assert_eq!(p_child.checkpoint_turn_budget, 2);
    }

    #[test]
    fn route_task_respects_quality_floor_capacity_and_ecta() {
        let bucket = make_bucket("validation", "validate", 1, 1, "standalone", "single");
        let shape = classify_prompt_shape("Validate schema compliance and assert pass", false, 0);
        let cands = vec![
            CandidateEvidence {
                provider: "codex".to_string(),
                model: "gpt-6-luna".to_string(),
                effort: "low".to_string(),
                starts: 7,
                passed: 6,
                first_call_tokens: Some(11_855),
                mean_followup_tokens: Some(12_783),
                tokens_per_accept: Some(13_681),
                intervention_rate_bps: 0,
                retry_rate_bps: 1_429,
                hold: None,
            },
            CandidateEvidence {
                provider: "claude".to_string(),
                model: "claude-opus".to_string(),
                effort: "high".to_string(),
                starts: 7,
                passed: 7,
                first_call_tokens: Some(25_000),
                mean_followup_tokens: Some(0),
                tokens_per_accept: Some(25_000),
                intervention_rate_bps: 0,
                retry_rate_bps: 0,
                hold: None,
            },
        ];

        // With both providers having headroom, cheaper ECTA meeting >=70% wins.
        let ok_headroom = vec![
            ProviderHeadroom { provider: "codex".to_string(), remaining_pct: Some(60), capped: false, available: true },
            ProviderHeadroom { provider: "claude".to_string(), remaining_pct: Some(80), capped: false, available: true },
        ];
        let d1 = route_task(&bucket, &shape, &cands, &[], &[], &ok_headroom);
        assert_eq!(d1.evidence_tier, EvidenceTier::ExactScope);
        assert_eq!(d1.recommended_model.as_deref(), Some("gpt-6-luna"));
        assert_eq!(d1.hold_reason, None);

        // When codex hits <=5% capacity reserve, router switches cleanly to claude.
        let low_codex = vec![
            ProviderHeadroom { provider: "codex".to_string(), remaining_pct: Some(4), capped: false, available: true },
            ProviderHeadroom { provider: "claude".to_string(), remaining_pct: Some(80), capped: false, available: true },
        ];
        let d2 = route_task(&bucket, &shape, &cands, &[], &[], &low_codex);
        assert_eq!(d2.recommended_model.as_deref(), Some("claude-opus"));
    }

    #[test]
    fn active_control_triggers_checkpoint_spec_tighten_and_circuit_break() {
        let base = ActiveTaskMetrics {
            task_id: 1,
            state: "running".to_string(),
            horizon_class: HorizonClass::LongHorizon,
            checkpoint_turn_budget: 4,
            attempts: 1,
            turns: 2,
            human_interventions: 0,
            checks_failed: 0,
            checks_passed: 0,
            limit_hits: 0,
            currently_limited: false,
            child_count: 0,
            active_seconds: 120,
        };
        assert_eq!(evaluate_active_control(&base).signal, ControlSignal::Nominal);

        let mut cp = base.clone();
        cp.turns = 4;
        let d_cp = evaluate_active_control(&cp);
        assert_eq!(d_cp.signal, ControlSignal::CheckpointDue);
        assert!(d_cp.checkpoint_due);

        let mut spec = base.clone();
        spec.human_interventions = 2;
        assert_eq!(
            evaluate_active_control(&spec).signal,
            ControlSignal::TightenSpecFirst
        );

        let mut cb = base.clone();
        cb.attempts = 3;
        assert_eq!(
            evaluate_active_control(&cb).signal,
            ControlSignal::CircuitBreak
        );

        let mut lim = base;
        lim.currently_limited = true;
        lim.limit_hits = 1;
        assert_eq!(
            evaluate_active_control(&lim).signal,
            ControlSignal::SwitchCapacity
        );
    }

    #[test]
    fn compute_insights_tracks_tail_and_brier_calibration() {
        let ep1 = TelemetryEpisode {
            schema_version: 1,
            event_kind: "task_settled".to_string(),
            project_hash: "abc".to_string(),
            task_id: 1,
            recorded_at_secs: 1_700_000_000,
            family: "validation".to_string(),
            operation: "validate".to_string(),
            complexity: 2,
            difficulty: 2,
            role: "delegated".to_string(),
            sources: "single".to_string(),
            horizon_class: HorizonClass::Atomic,
            queue_strategy: QueueStrategy::StandaloneDirect,
            word_bucket: 1,
            has_acceptance_cue: true,
            has_parent: true,
            child_count: 0,
            distinct_child_providers: 0,
            provider: "codex".to_string(),
            requested_model: Some("gpt-6-luna".to_string()),
            served_model: Some("gpt-6-luna".to_string()),
            effort: Some("low".to_string()),
            attempts: 1,
            model_switches: 0,
            effort_escalations: 0,
            provider_switches: 0,
            limit_hits: 0,
            human_interventions: 0,
            turns: 1,
            queue_wait_secs: Some(5),
            active_secs: Some(30),
            elapsed_secs: Some(35),
            tokens_total: Some(12_000),
            tokens_fresh: Some(2_000),
            quota_delta_bps: Some(10),
            checks_passed: 1,
            checks_failed: 0,
            files_changed: Some(2),
            insertions: Some(20),
            deletions: Some(5),
            resolution: "finished".to_string(),
            verdict: Some("pass".to_string()),
            interrupted: false,
            checkpoint_turn_budget: 2,
            over_turn_budget: false,
            predicted_model: Some("gpt-6-luna".to_string()),
            predicted_effort: Some("low".to_string()),
            predicted_pass_bps: Some(8_000),
            predicted_hold_reason: None,
            matched_recommendation: Some(true),
        };
        let mut ep2 = ep1.clone();
        ep2.task_id = 2;
        ep2.has_parent = false;
        ep2.role = "coordinator".to_string();
        ep2.turns = 5;
        ep2.attempts = 2;
        ep2.tokens_total = Some(48_000);
        ep2.verdict = Some("fail".to_string());
        ep2.predicted_pass_bps = Some(5_000);
        ep2.matched_recommendation = Some(false);

        let ins = compute_insights(&[ep1, ep2]);
        assert_eq!(ins.settled_episodes, 2);
        assert_eq!(ins.turn_1_count, 1);
        assert_eq!(ins.turn_4_plus_count, 1);
        // 5 of 6 total turns in 4+ tail -> 8333 bps.
        assert_eq!(ins.tail_turn_share_bps, 8_333);
        assert_eq!(ins.delegated_1turn_bps, Some(10_000));
        assert_eq!(ins.monolithic_1turn_bps, Some(0));
        // Retry token share: 48_000 / 60_000 = 8000 bps.
        assert_eq!(ins.retry_token_share_bps, Some(8_000));
        // Brier: ((0.8 - 1)^2 + (0.5 - 0)^2) / 2 = (0.04 + 0.25) / 2 = 0.145 -> 145_000 micro.
        assert_eq!(ins.brier_score_micro, Some(145_000));
    }
}
