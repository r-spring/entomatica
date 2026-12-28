//! Legacy pure, zero-I/O, zero-float Long Horizon control and model-routing algorithm (`horizon-control-v1`).
//!
//! Deprecated built-in surface kept for compatibility during migration to the Verified-Rust
//! Ento-zon v2 native add-on (`ento-zon-validate`, `ento-zon-select`, `ento-zon-plan`) and
//! `entomatica measure`. Grounded in the empirical LongHoriZen studies (`Card-Study.md`,
//! `DELIVERY-STUDY.md`, `Research-Hub.md`, `ROADMAP.md`): deterministic local checks before paid
//! model calls, pre-execution-only classification, turn-4 long-tail checkpoints, single-retry
//! circuit breaking, and integer ECTA selection subject to Laplace quality floor >= 70%
//! (`starts >= 5`) and live capacity headroom (`remaining_pct > 5`). Advisory/shadow-logged only;
//! never calls models.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BucketSpec {
    pub family: String, pub operation: String, pub complexity: u8,
    pub difficulty: u8, pub role: String, pub sources: String,
}

impl BucketSpec {
    #[must_use] pub fn bucket_key(&self) -> String { format!("{}/{}/{}", self.family, self.complexity, self.difficulty) }
    #[must_use] pub fn scope_key(&self) -> String { format!("{}/{}/{}", self.operation, self.role, self.sources) }
}

pub const ALGO_POLICY: &str = "horizon-control-v1";
pub const MIN_STARTS: u64 = 5;
pub const MIN_PASS_BPS: u32 = 7_000;
pub const CAPACITY_RESERVE_PCT: u8 = 5;
pub const LONG_TAIL_TURN_THRESHOLD: u64 = 4;
pub const ATOMIC_TURN_BUDGET: u64 = 2;
pub const MAX_SAME_DEFECT_RETRIES: u32 = 1;
pub const HUMAN_INTERVENTION_SPEC_THRESHOLD: u32 = 2;
pub const BPS_SCALE: u32 = 10_000;
pub const ATTENTION_PENALTY_BPS: u32 = 1_000;

const _: () = assert!(MIN_STARTS >= 1);
const _: () = assert!(MIN_PASS_BPS > 0 && MIN_PASS_BPS <= BPS_SCALE);
const _: () = assert!(CAPACITY_RESERVE_PCT < 100);
const _: () = assert!(ATOMIC_TURN_BUDGET < LONG_TAIL_TURN_THRESHOLD);
const _: () = assert!(BPS_SCALE == 10_000);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HorizonClass { #[default] Atomic, BoundedMulti, LongHorizon, Consequential }

impl HorizonClass {
    pub const fn as_str(self) -> &'static str {
        match self { Self::Atomic => "atomic", Self::BoundedMulti => "bounded_multi", Self::LongHorizon => "long_horizon", Self::Consequential => "consequential" }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueStrategy { LocalDeterministicFirst, #[default] StandaloneDirect, DecomposeCoordinator, ManualGate }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceTier { ExactScope, FamilyBucket, NeighborPrior, Abstain }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EscalationCause { MissingSpec, EnvironmentOrLimit, ExecutionOrCheckFailure, ReasoningBoundary, RepeatedSameDefect }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlSignal { Nominal, CheckpointDue, TightenSpecFirst, EscalateTier, CircuitBreak, SwitchCapacity }

impl ControlSignal {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nominal => "nominal", Self::CheckpointDue => "checkpoint_due",
            Self::TightenSpecFirst => "tighten_spec_first", Self::EscalateTier => "escalate_tier",
            Self::CircuitBreak => "circuit_break", Self::SwitchCapacity => "switch_capacity",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptShape {
    pub word_bucket: u8, pub step_cues: u16, pub has_acceptance_cue: bool, pub has_multi_source_cue: bool,
    pub has_deterministic_math_cue: bool, pub has_consequential_cue: bool, pub has_parent: bool, pub depends_on_count: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HorizonProfile {
    pub horizon_class: HorizonClass, pub queue_strategy: QueueStrategy, pub checkpoint_turn_budget: u64,
    pub max_same_defect_retries: u32, pub recommended_role: &'static str, pub rationale: &'static str,
}

impl HorizonProfile {
    const fn new(
        horizon_class: HorizonClass, queue_strategy: QueueStrategy, checkpoint_turn_budget: u64,
        max_same_defect_retries: u32, recommended_role: &'static str, rationale: &'static str,
    ) -> Self {
        Self { horizon_class, queue_strategy, checkpoint_turn_budget, max_same_defect_retries, recommended_role, rationale }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateEvidence {
    pub provider: String, pub model: String, pub effort: String, pub starts: u64, pub passed: u64,
    pub first_call_tokens: Option<u64>, pub mean_followup_tokens: Option<u64>, pub tokens_per_accept: Option<u64>,
    pub intervention_rate_bps: u32, pub retry_rate_bps: u32, pub hold: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderHeadroom {
    pub provider: String, pub remaining_pct: Option<u8>, pub capped: bool, pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoredCandidate {
    pub provider: String, pub model: String, pub effort: String, pub starts: u64, pub passed: u64,
    pub estimated_pass_bps: u32, pub ecta_tokens: Option<u64>, pub eligible: bool, pub hold_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDecision {
    pub policy: String, pub bucket_key: String, pub horizon_class: HorizonClass, pub queue_strategy: QueueStrategy,
    pub checkpoint_turn_budget: u64, pub max_same_defect_retries: u32, pub evidence_tier: EvidenceTier,
    pub recommended_provider: Option<String>, pub recommended_model: Option<String>, pub recommended_effort: Option<String>,
    pub expected_pass_bps: Option<u32>, pub expected_ecta_tokens: Option<u64>, pub confidence_bps: u32,
    pub hold_reason: Option<String>, pub rationale: String, pub alternatives: Vec<ScoredCandidate>,
}

impl RouteDecision {
    fn abstain(p: &HorizonProfile, bucket_key: String, hold: impl Into<String>, rationale: impl Into<String>, alternatives: Vec<ScoredCandidate>) -> Self {
        Self {
            policy: ALGO_POLICY.into(), bucket_key, horizon_class: p.horizon_class, queue_strategy: p.queue_strategy,
            checkpoint_turn_budget: p.checkpoint_turn_budget, max_same_defect_retries: p.max_same_defect_retries,
            evidence_tier: EvidenceTier::Abstain, recommended_provider: None, recommended_model: None,
            recommended_effort: None, expected_pass_bps: None, expected_ecta_tokens: None, confidence_bps: 0,
            hold_reason: Some(hold.into()), rationale: rationale.into(), alternatives,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveTaskMetrics {
    pub task_id: u32, pub state: String, pub horizon_class: HorizonClass, pub checkpoint_turn_budget: u64,
    pub attempts: u32, pub turns: u64, pub human_interventions: u32, pub checks_failed: u32, pub checks_passed: u32,
    pub limit_hits: u32, pub currently_limited: bool, pub child_count: u32, pub active_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlDirective {
    pub task_id: u32, pub signal: ControlSignal, pub checkpoint_due: bool,
    pub escalation_cause: Option<EscalationCause>, pub action: String, pub reason: String,
}

impl ControlDirective {
    fn new(task_id: u32, signal: ControlSignal, checkpoint_due: bool, escalation_cause: Option<EscalationCause>, action: impl Into<String>, reason: impl Into<String>) -> Self {
        Self { task_id, signal, checkpoint_due, escalation_cause, action: action.into(), reason: reason.into() }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryEpisode {
    pub schema_version: u32, pub event_kind: String, pub project_hash: String, pub task_id: u32, pub recorded_at_secs: u64,
    pub family: String, pub operation: String, pub complexity: u8, pub difficulty: u8, pub role: String, pub sources: String,
    pub horizon_class: HorizonClass, pub queue_strategy: QueueStrategy, pub word_bucket: u8,
    pub has_acceptance_cue: bool, pub has_parent: bool, pub child_count: u32, pub distinct_child_providers: u32,
    pub provider: String, pub requested_model: Option<String>, pub served_model: Option<String>, pub effort: Option<String>,
    pub attempts: u32, pub model_switches: u32, pub effort_escalations: u32, pub provider_switches: u32,
    pub limit_hits: u32, pub human_interventions: u32, pub turns: u64,
    pub queue_wait_secs: Option<u64>, pub active_secs: Option<u64>, pub elapsed_secs: Option<u64>,
    pub tokens_total: Option<u64>, pub tokens_fresh: Option<u64>, pub quota_delta_bps: Option<i32>,
    pub checks_passed: u32, pub checks_failed: u32,
    pub files_changed: Option<u32>, pub insertions: Option<u64>, pub deletions: Option<u64>,
    pub resolution: String, pub verdict: Option<String>, pub interrupted: bool,
    pub checkpoint_turn_budget: u64, pub over_turn_budget: bool,
    pub predicted_model: Option<String>, pub predicted_effort: Option<String>,
    pub predicted_pass_bps: Option<u32>, pub predicted_hold_reason: Option<String>, pub matched_recommendation: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelScoreRow {
    pub provider: String, pub model: String, pub effort: String,
    pub episodes: u64, pub passes: u64, pub misses: u64, pub unreviewed: u64, pub metered: u64,
    pub mean_turns_tenths: u64, pub mean_interventions_tenths: u64,
    pub mean_active_secs: Option<u64>, pub mean_tokens: Option<u64>, pub retry_rate_bps: u32,
    pub trouble: u64, pub checks_passed: u64, pub checks_failed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceGap {
    pub bucket_key: String, pub episodes: u64, pub unreviewed: u64, pub retried: u64,
    pub long_tail_episodes: u64, pub interventions: u64, pub priority_score: u64, pub next_step: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MethodologyInsights {
    pub policy: String, pub total_episodes: u64, pub settled_episodes: u64, pub metered_episodes: u64,
    pub verdict_episodes: u64, pub passes: u64, pub misses: u64,
    pub ungraded_trouble: u64, pub ungraded_clean: u64, pub checks_passed: u64, pub checks_failed: u64,
    pub turn_1_count: u64, pub turn_2_3_count: u64, pub turn_4_plus_count: u64, pub tail_turn_share_bps: u32,
    pub delegated_1turn_bps: Option<u32>, pub monolithic_1turn_bps: Option<u32>,
    pub retry_rate_bps: u32, pub escalation_rate_bps: u32, pub limit_hit_rate_bps: u32, pub intervention_rate_bps: u32,
    pub retry_token_share_bps: Option<u32>, pub median_queue_wait_secs: Option<u64>,
    pub shadow_predictions: u64, pub shadow_matched: u64,
    pub shadow_match_pass_bps: Option<u32>, pub shadow_override_pass_bps: Option<u32>,
    pub brier_score_micro: Option<u64>, pub model_scorecard: Vec<ModelScoreRow>, pub top_evidence_gaps: Vec<EvidenceGap>,
}

/// Exact integer Laplace pass estimate in basis points: `round((passed + 1) * 10_000 / (starts + 2))`.
#[must_use]
pub const fn laplace_pass_bps(passed: u64, starts: u64) -> u32 {
    let clamped = if passed > starts { starts } else { passed };
    let num = (clamped as u128).saturating_add(1).saturating_mul(BPS_SCALE as u128);
    let den = (starts as u128).saturating_add(2);
    let r = num.saturating_add(den / 2) / den;
    if r > BPS_SCALE as u128 { BPS_SCALE } else { r as u32 }
}

/// Exact integer Laplace quality floor test (`(passed + 1) * 10_000 >= MIN_PASS_BPS * (starts + 2)`).
#[must_use]
pub const fn meets_quality_floor(passed: u64, starts: u64) -> bool {
    let clamped = if passed > starts { starts } else { passed };
    (clamped as u128).saturating_add(1).saturating_mul(BPS_SCALE as u128)
        >= (starts as u128).saturating_add(2).saturating_mul(MIN_PASS_BPS as u128)
}

/// Exact integer percentage in basis points (`0..=10_000`).
#[must_use]
pub const fn ratio_bps(num: u64, den: u64) -> u32 {
    if den == 0 { return 0; }
    let clamped = if num > den { den } else { num };
    let d = den as u128;
    let r = (clamped as u128).saturating_mul(BPS_SCALE as u128).saturating_add(d / 2) / d;
    if r > BPS_SCALE as u128 { BPS_SCALE } else { r as u32 }
}

/// Exact integer Expected Cost Through Acceptance (ECTA) with human-attention overhead weighting.
#[must_use]
pub const fn expected_cost_through_acceptance(first_call_tokens: u64, miss_rate_bps: u32, followup_tokens: u64, intervention_rate_bps: u32) -> u64 {
    let (scale, half) = (BPS_SCALE as u128, (BPS_SCALE / 2) as u128);
    let miss = if miss_rate_bps > BPS_SCALE { BPS_SCALE } else { miss_rate_bps } as u128;
    let intr = if intervention_rate_bps > BPS_SCALE { BPS_SCALE } else { intervention_rate_bps } as u128;
    let expected_repair = miss.saturating_mul(followup_tokens as u128).saturating_add(half) / scale;
    let base_path = (first_call_tokens as u128).saturating_add(expected_repair);
    let penalty_bps = intr.saturating_mul(ATTENTION_PENALTY_BPS as u128).saturating_add(half) / scale;
    let total = base_path.saturating_add(base_path.saturating_mul(penalty_bps).saturating_add(half) / scale);
    if total > u64::MAX as u128 { u64::MAX } else { total as u64 }
}

const STEP_KWS: &[&str] = &["wave ", "phase ", "stage ", "milestone ", "step "];
const ACCEPTANCE_KWS: &[&str] = &["acceptance", "expected", "verify", "assert", "test passes", "must pass", "criteria", "pass condition", "cargo test", "npm test", "pytest", "unittest"];
const MULTI_SOURCE_KWS: &[&str] = &["across ", "reconcile", "both repos", "multiple ", "join ", "cross-repo", "cross-project", "integrate", "migration", "end-to-end", "worktree", "swarm"];
const MATH_KWS: &[&str] = &["how many are present", "count how many", "sum of ", "remaining count", "tick positions", "interval overlap"];
const CONSEQUENTIAL_KWS: &[&str] = &["delete production", "drop table", "force push", "force-push", "publish to marketplace", "send email", "charge ", "billing", "rotate secret", "uninstall ", "destroy ", "irreversible"];

/// Extracts pre-execution structural cues from a prompt in a single linear pass (zero regex).
#[must_use]
pub fn classify_prompt_shape(prompt: &str, has_parent: bool, depends_on_count: u16) -> PromptShape {
    let word_bucket = match prompt.split_whitespace().count() { ..=39 => 0, 40..=149 => 1, 150..=399 => 2, _ => 3 };
    let lower = prompt.to_ascii_lowercase();
    let mut step_cues = lower.lines().filter(|l| {
        let t = l.trim_start();
        t.starts_with("- ") || t.starts_with("* ")
            || (t.bytes().next().is_some_and(|b| b.is_ascii_digit()) && (t.contains(". ") || t.contains(") ")))
    }).count().min(u16::MAX as usize) as u16;
    for kw in STEP_KWS { if lower.contains(kw) { step_cues = step_cues.saturating_add(1); } }
    PromptShape {
        word_bucket, step_cues,
        has_acceptance_cue: contains_any(&lower, ACCEPTANCE_KWS),
        has_multi_source_cue: contains_any(&lower, MULTI_SOURCE_KWS),
        has_deterministic_math_cue: (lower.contains("initial x=") && lower.contains("each tick"))
            || (lower.contains("records,") && lower.contains("missing") && lower.contains("present"))
            || contains_any(&lower, MATH_KWS),
        has_consequential_cue: contains_any(&lower, CONSEQUENTIAL_KWS),
        has_parent, depends_on_count,
    }
}

/// Derives the pre-execution horizon shape and tight-control budget.
#[must_use]
pub fn classify_horizon(bucket: &BucketSpec, shape: &PromptShape) -> HorizonProfile {
    let role = if shape.has_parent { "delegated" } else { "standalone" };
    if shape.has_consequential_cue {
        return HorizonProfile::new(HorizonClass::Consequential, QueueStrategy::ManualGate, ATOMIC_TURN_BUDGET, 0, "standalone",
            "Consequential or irreversible scope requires explicit operator approval and manual model choice.");
    }
    let (c, d) = (bucket.complexity.clamp(1, 5), bucket.difficulty.clamp(1, 5));
    let sources_is_join = bucket.sources.eq_ignore_ascii_case("join");
    if shape.has_deterministic_math_cue && c <= 2 && d <= 2 {
        return HorizonProfile::new(HorizonClass::Atomic, QueueStrategy::LocalDeterministicFirst, ATOMIC_TURN_BUDGET, MAX_SAME_DEFECT_RETRIES, role,
            "Structured count/arithmetic checks succeed deterministically at zero model tokens (Card-Study & Delivery-Study).");
    }
    let is_long = c >= 3 || d >= 3 || bucket.role.eq_ignore_ascii_case("coordinator")
        || shape.step_cues >= 3 || shape.depends_on_count >= 2 || (sources_is_join && (c >= 2 || shape.has_multi_source_cue));
    if is_long && !shape.has_parent {
        return HorizonProfile::new(HorizonClass::LongHorizon, QueueStrategy::DecomposeCoordinator, LONG_TAIL_TURN_THRESHOLD, MAX_SAME_DEFECT_RETRIES, "coordinator",
            "High complexity, cross-source reconciliation, or multi-step scope sits in the 4+-turn tail; decompose into bounded 1-turn subtasks with structured checkpoints.");
    }
    if shape.has_parent && c <= 2 && d <= 2 && !sources_is_join {
        return HorizonProfile::new(HorizonClass::Atomic, QueueStrategy::StandaloneDirect, ATOMIC_TURN_BUDGET, MAX_SAME_DEFECT_RETRIES, "delegated",
            "Bounded delegated subtask; 72% of scoped delegated cards finish in 1 turn.");
    }
    if c <= 1 && d <= 2 && bucket.sources.eq_ignore_ascii_case("single") && !shape.has_multi_source_cue {
        return HorizonProfile::new(HorizonClass::Atomic, QueueStrategy::StandaloneDirect, ATOMIC_TURN_BUDGET, MAX_SAME_DEFECT_RETRIES, role,
            "Single-source, low-complexity job suitable for a fast direct run.");
    }
    HorizonProfile::new(
        if is_long { HorizonClass::LongHorizon } else { HorizonClass::BoundedMulti },
        QueueStrategy::StandaloneDirect, LONG_TAIL_TURN_THRESHOLD, MAX_SAME_DEFECT_RETRIES, role,
        "Bounded multi-turn task; checkpoint at turn 4 and fix spec/contract gaps before escalating effort.",
    )
}

/// Evaluates candidate evidence and live provider headroom to produce a shadow-mode `RouteDecision`.
#[must_use]
pub fn route_task(
    bucket: &BucketSpec, shape: &PromptShape, exact_candidates: &[CandidateEvidence],
    family_candidates: &[CandidateEvidence], neighbor_candidates: &[CandidateEvidence], headroom: &[ProviderHeadroom],
) -> RouteDecision {
    let profile = classify_horizon(bucket, shape);
    let bucket_key = bucket.bucket_key();
    if profile.horizon_class == HorizonClass::Consequential {
        return RouteDecision::abstain(&profile, bucket_key, "manual_decision", profile.rationale, Vec::new());
    }
    if profile.queue_strategy == QueueStrategy::LocalDeterministicFirst {
        let mut d = RouteDecision::abstain(&profile, bucket_key, "deterministic_local_first", profile.rationale, Vec::new());
        (d.expected_pass_bps, d.expected_ecta_tokens, d.confidence_bps) = (Some(BPS_SCALE), Some(0), 9_000);
        return d;
    }
    let tiers: [(EvidenceTier, &[CandidateEvidence], u32, &str); 3] = [
        (EvidenceTier::ExactScope, exact_candidates, BPS_SCALE, "Exact scope evidence"),
        (EvidenceTier::FamilyBucket, family_candidates, 8_000, "Family/score bucket evidence"),
        (EvidenceTier::NeighborPrior, neighbor_candidates, 5_500, "Distance-1 neighbor prior (advisory)"),
    ];
    let (mut fallback_scored, mut fallback_hold) = (Vec::new(), None);
    for (tier, cands, weight_bps, note) in tiers {
        if cands.is_empty() { continue; }
        let scored = score_candidates(cands, headroom);
        if let Some(best) = scored.iter().find(|c| c.eligible) {
            let confidence_bps = (((sample_confidence_bps(best.starts) as u128)
                .saturating_mul(weight_bps as u128).saturating_add((BPS_SCALE / 2) as u128)) / (BPS_SCALE as u128)) as u32;
            return RouteDecision {
                policy: ALGO_POLICY.into(), bucket_key, horizon_class: profile.horizon_class,
                queue_strategy: profile.queue_strategy, checkpoint_turn_budget: profile.checkpoint_turn_budget,
                max_same_defect_retries: profile.max_same_defect_retries, evidence_tier: tier,
                recommended_provider: Some(best.provider.clone()), recommended_model: Some(best.model.clone()),
                recommended_effort: Some(best.effort.clone()), expected_pass_bps: Some(best.estimated_pass_bps),
                expected_ecta_tokens: best.ecta_tokens, confidence_bps, hold_reason: None,
                rationale: format!("{note}: {} {} meets >=70% quality floor ({}/{} passed) with lowest expected cost through acceptance. {}",
                    best.model, best.effort, best.passed, best.starts, profile.rationale),
                alternatives: scored,
            };
        }
        if fallback_scored.is_empty() { fallback_hold = dominant_hold_reason(&scored); fallback_scored = scored; }
    }
    let hold = fallback_hold.unwrap_or_else(|| "sparse_evidence".into());
    let rationale = format!("Abstaining ({hold}); accumulating passive metered observations. {}", profile.rationale);
    RouteDecision::abstain(&profile, bucket_key, hold, rationale, fallback_scored)
}

/// Evaluates deterministic live control signals for an active, review, or failed task.
#[must_use]
pub fn evaluate_active_control(m: &ActiveTaskMetrics) -> ControlDirective {
    if m.currently_limited {
        return ControlDirective::new(m.task_id, ControlSignal::SwitchCapacity, false, Some(EscalationCause::EnvironmentOrLimit),
            "Keep the same model/effort tier and switch to an account or provider with headroom.",
            format!("Task hit a provider usage limit ({} limit hit(s)); do not treat capacity stops as quality failures.", m.limit_hits.max(1)));
    }
    let checkpoint_due = m.turns >= m.checkpoint_turn_budget && m.checkpoint_turn_budget > 0;
    if m.attempts >= 3 || m.checks_failed >= 3 {
        return ControlDirective::new(m.task_id, ControlSignal::CircuitBreak, checkpoint_due, Some(EscalationCause::RepeatedSameDefect),
            "Stop blind retries. Inspect the failing contract/diff, add a deterministic check, or decompose into smaller subtasks.",
            format!("{} attempts and {} failed check runs; repeated retries without changing the contract waste tokens.", m.attempts, m.checks_failed));
    }
    if m.human_interventions >= HUMAN_INTERVENTION_SPEC_THRESHOLD || (m.checks_failed >= 2 && m.checks_passed == 0) {
        return ControlDirective::new(m.task_id, ControlSignal::TightenSpecFirst, checkpoint_due, Some(EscalationCause::MissingSpec),
            "Add one concrete typed example and explicit acceptance check before increasing model effort.",
            format!("{} clarification pauses and {} failed check runs indicate contract ambiguity rather than raw model capacity.", m.human_interventions, m.checks_failed));
    }
    if m.state == "failed" && m.attempts <= 2 && m.checks_failed <= 1 {
        return ControlDirective::new(m.task_id, ControlSignal::EscalateTier, checkpoint_due, Some(EscalationCause::ReasoningBoundary),
            "Attach the concrete failing diagnosis and step up one effort or model tier.",
            "Single failure with clean spec; escalate one tier with diagnosis rather than repeating unchanged.");
    }
    if checkpoint_due {
        let extra = if m.horizon_class == HorizonClass::LongHorizon && m.child_count == 0 {
            " Consider splitting remaining independent slices into delegated 1-turn subtasks."
        } else { "" };
        return ControlDirective::new(m.task_id, ControlSignal::CheckpointDue, true, None,
            format!("Write a compact checkpoint (progress, constraints, verified checks, next step) before continuing or handing off.{extra}"),
            format!("Reached {} turns (budget: {} for {}); checkpoints preserve constraints while trimming stale context.", m.turns, m.checkpoint_turn_budget, m.horizon_class.as_str()));
    }
    ControlDirective::new(m.task_id, ControlSignal::Nominal, false, None, "Continue normally within turn and retry budget.",
        format!("{} turn(s), {} attempt(s), {} intervention(s).", m.turns, m.attempts, m.human_interventions))
}

/// Whether the board's own record says that a settled task did not go well: thrown away, failed a check,
/// given a stronger setting, started over in a new conversation, or taken up again after it was done.
/// Restarts, turns and a change of account are left out, since a usage limit causes those too.
/// Weaker than the user's grade, so it is shown beside grades and never counted as one or used for routing.
fn went_badly(ep: &TelemetryEpisode, redone: bool) -> bool {
    redone || ep.resolution == "discarded" || ep.checks_failed > 0
        || (ep.limit_hits == 0 && (ep.model_switches > 0 || ep.effort_escalations > 0))
}

/// Tasks started over in a new conversation, or put back to work after they had settled.
fn redone_tasks(episodes: &[TelemetryEpisode]) -> BTreeSet<(&str, u32)> {
    let (mut settled, mut redone) = (BTreeSet::new(), BTreeSet::new());
    for ep in episodes {
        let key = (ep.project_hash.as_str(), ep.task_id);
        match ep.event_kind.as_str() {
            "task_settled" => { settled.insert(key); }
            "task_continued" => { redone.insert(key); }
            "task_requeued" if settled.contains(&key) => { redone.insert(key); }
            _ => {}
        }
    }
    redone
}

#[derive(Default)]
struct ModelAgg {
    trouble: u64, checks_passed: u64, checks_failed: u64,
    episodes: u64, passes: u64, misses: u64, unreviewed: u64, metered: u64,
    turns_sum: u64, interventions_sum: u64, active_sum: u64, active_count: u64, tokens_sum: u64, retried: u64,
}

impl ModelAgg {
    fn add(&mut self, ep: &TelemetryEpisode, is_pass: bool, is_miss: bool, retried: bool) {
        self.episodes = self.episodes.saturating_add(1);
        if is_pass { self.passes = self.passes.saturating_add(1); } else if is_miss { self.misses = self.misses.saturating_add(1); } else { self.unreviewed = self.unreviewed.saturating_add(1); }
        self.turns_sum = self.turns_sum.saturating_add(ep.turns);
        self.interventions_sum = self.interventions_sum.saturating_add(u64::from(ep.human_interventions));
        if let Some(secs) = ep.active_secs { self.active_sum = self.active_sum.saturating_add(secs); self.active_count = self.active_count.saturating_add(1); }
        if let Some(toks) = ep.tokens_total { self.metered = self.metered.saturating_add(1); self.tokens_sum = self.tokens_sum.saturating_add(toks); }
        if retried { self.retried = self.retried.saturating_add(1); }
    }
    fn into_row(self, provider: String, model: String, effort: String) -> ModelScoreRow {
        ModelScoreRow {
            provider, model, effort, episodes: self.episodes, passes: self.passes, misses: self.misses, unreviewed: self.unreviewed, metered: self.metered,
            mean_turns_tenths: div_round_u64(self.turns_sum.saturating_mul(10), self.episodes),
            mean_interventions_tenths: div_round_u64(self.interventions_sum.saturating_mul(10), self.episodes),
            mean_active_secs: (self.active_count > 0).then(|| div_round_u64(self.active_sum, self.active_count)),
            mean_tokens: (self.metered > 0).then(|| div_round_u64(self.tokens_sum, self.metered)),
            retry_rate_bps: ratio_bps(self.retried, self.episodes),
            trouble: self.trouble, checks_passed: self.checks_passed, checks_failed: self.checks_failed,
        }
    }
}

#[derive(Default)]
struct GapAgg { episodes: u64, unreviewed: u64, retried: u64, long_tail: u64, interventions: u64 }

impl GapAgg {
    fn add(&mut self, ep: &TelemetryEpisode, reviewed: bool, retried: bool) {
        self.episodes = self.episodes.saturating_add(1);
        if !reviewed { self.unreviewed = self.unreviewed.saturating_add(1); }
        if retried { self.retried = self.retried.saturating_add(1); }
        if ep.turns >= LONG_TAIL_TURN_THRESHOLD { self.long_tail = self.long_tail.saturating_add(1); }
        self.interventions = self.interventions.saturating_add(u64::from(ep.human_interventions));
    }
    fn into_gap(self, bucket_key: String) -> EvidenceGap {
        let priority_score = self.episodes.saturating_mul(2).saturating_add(self.retried.saturating_mul(5))
            .saturating_add(self.long_tail.saturating_mul(4)).saturating_add(self.interventions.saturating_mul(2))
            .saturating_add(self.unreviewed.saturating_mul(3));
        let next_step = if self.unreviewed > 0 && self.unreviewed.saturating_mul(2) >= self.episodes {
            "Grade pending Pass/Miss verdicts on Finish or Merge to unlock routing.".into()
        } else if self.retried > 0 {
            "Inspect retry defects and add typed acceptance examples before tier escalation.".into()
        } else if self.long_tail > 0 {
            "Enforce turn-4 checkpoints and split independent slices into delegated subtasks.".into()
        } else if self.episodes < MIN_STARTS {
            format!("Collect {} more metered starts to reach the 5-start routing floor.", MIN_STARTS.saturating_sub(self.episodes))
        } else {
            "Ready for paired comparison in LongHoriZen research hub.".into()
        };
        EvidenceGap { bucket_key, episodes: self.episodes, unreviewed: self.unreviewed, retried: self.retried, long_tail_episodes: self.long_tail, interventions: self.interventions, priority_score, next_step }
    }
}

/// Aggregates accumulated passive telemetry episodes into closed-loop calibration & methodology insights.
#[must_use]
pub fn compute_insights(episodes: &[TelemetryEpisode]) -> MethodologyInsights {
    let redone = redone_tasks(episodes);
    let (mut bad_n, mut clean_n, mut chk_ok, mut chk_bad) = (0u64, 0u64, 0u64, 0u64);
    let settled: Vec<&TelemetryEpisode> = episodes.iter().filter(|e| e.event_kind == "task_settled").collect();
    let (mut metered, mut verdict, mut passes, mut misses) = (0u64, 0u64, 0u64, 0u64);
    let (mut t1, mut t23, mut t4p, mut total_turns, mut tail_turns) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut del_t, mut del_1, mut mono_t, mut mono_1) = (0u64, 0u64, 0u64, 0u64);
    let (mut retried_n, mut escal_n, mut lim_n, mut intr_n, mut tot_tok, mut ret_tok) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut sh_pred, mut sh_match, mut sm_v, mut sm_p, mut so_v, mut so_p) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut brier_sum, mut brier_n) = (0u128, 0u64);
    let (mut waits, mut by_model, mut by_bucket) = (Vec::new(), BTreeMap::<_, ModelAgg>::new(), BTreeMap::<_, GapAgg>::new());

    for ep in &settled {
        let (is_pass, is_miss) = (ep.verdict.as_deref() == Some("pass"), ep.verdict.as_deref() == Some("fail"));
        let reviewed = is_pass || is_miss;
        if ep.tokens_total.is_some() { metered = metered.saturating_add(1); }
        if is_pass { verdict = verdict.saturating_add(1); passes = passes.saturating_add(1); }
        else if is_miss { verdict = verdict.saturating_add(1); misses = misses.saturating_add(1); }
        if ep.turns > 0 {
            total_turns = total_turns.saturating_add(ep.turns);
            if ep.turns == 1 { t1 = t1.saturating_add(1); }
            else if ep.turns < LONG_TAIL_TURN_THRESHOLD { t23 = t23.saturating_add(1); }
            else { t4p = t4p.saturating_add(1); tail_turns = tail_turns.saturating_add(ep.turns); }
            let (tot, one) = if ep.has_parent || ep.role == "delegated" { (&mut del_t, &mut del_1) } else { (&mut mono_t, &mut mono_1) };
            *tot = tot.saturating_add(1);
            if ep.turns == 1 { *one = one.saturating_add(1); }
        }
        let retried = ep.attempts > 1;
        if retried { retried_n = retried_n.saturating_add(1); }
        if ep.effort_escalations > 0 || ep.model_switches > 0 || ep.provider_switches > 0 { escal_n = escal_n.saturating_add(1); }
        if ep.limit_hits > 0 { lim_n = lim_n.saturating_add(1); }
        if ep.human_interventions > 0 { intr_n = intr_n.saturating_add(1); }
        if let Some(toks) = ep.tokens_total {
            tot_tok = tot_tok.saturating_add(toks);
            if retried { ret_tok = ret_tok.saturating_add(toks); }
        }
        if let Some(w) = ep.queue_wait_secs { waits.push(w); }
        if ep.predicted_model.is_some() {
            sh_pred = sh_pred.saturating_add(1);
            if ep.matched_recommendation == Some(true) {
                sh_match = sh_match.saturating_add(1);
                if reviewed { sm_v = sm_v.saturating_add(1); if is_pass { sm_p = sm_p.saturating_add(1); } }
            } else if ep.matched_recommendation == Some(false) && reviewed {
                so_v = so_v.saturating_add(1); if is_pass { so_p = so_p.saturating_add(1); }
            }
        }
        if let (Some(pred_bps), true) = (ep.predicted_pass_bps, reviewed) {
            let diff = (pred_bps as i64).saturating_sub(if is_pass { BPS_SCALE as i64 } else { 0 });
            brier_sum = brier_sum.saturating_add(((diff as i128).saturating_mul(diff as i128).unsigned_abs() + 50) / 100);
            brier_n = brier_n.saturating_add(1);
        }
        let model = ep.served_model.clone().or_else(|| ep.requested_model.clone()).unwrap_or_else(|| "default".into());
        let effort = ep.effort.clone().unwrap_or_else(|| "default".into());
        let agg = by_model.entry((ep.provider.clone(), model, effort)).or_default();
        agg.add(ep, is_pass, is_miss, retried);
        let bad = went_badly(ep, redone.contains(&(ep.project_hash.as_str(), ep.task_id)));
        if bad { agg.trouble = agg.trouble.saturating_add(1); }
        if !reviewed { let n = if bad { &mut bad_n } else { &mut clean_n }; *n = n.saturating_add(1); }
        if ep.checks_failed > 0 { agg.checks_failed = agg.checks_failed.saturating_add(1); chk_bad = chk_bad.saturating_add(1); }
        else if ep.checks_passed > 0 { agg.checks_passed = agg.checks_passed.saturating_add(1); chk_ok = chk_ok.saturating_add(1); }
        by_bucket.entry(format!("{}/{}/{}", ep.family, ep.complexity, ep.difficulty)).or_default().add(ep, reviewed, retried);
    }

    let settled_len = settled.len() as u64;
    let mut model_scorecard: Vec<ModelScoreRow> = by_model.into_iter().map(|((p, m, e), a)| a.into_row(p, m, e)).collect();
    model_scorecard.sort_by(|a, b| b.episodes.cmp(&a.episodes).then_with(|| a.provider.cmp(&b.provider)).then_with(|| a.model.cmp(&b.model)));
    let mut top_evidence_gaps: Vec<EvidenceGap> = by_bucket.into_iter().map(|(k, g)| g.into_gap(k)).collect();
    top_evidence_gaps.sort_by(|a, b| b.priority_score.cmp(&a.priority_score).then_with(|| a.bucket_key.cmp(&b.bucket_key)));
    top_evidence_gaps.truncate(8);

    MethodologyInsights {
        policy: ALGO_POLICY.into(), total_episodes: episodes.len() as u64, settled_episodes: settled_len,
        metered_episodes: metered, verdict_episodes: verdict, passes, misses,
        ungraded_trouble: bad_n, ungraded_clean: clean_n, checks_passed: chk_ok, checks_failed: chk_bad,
        turn_1_count: t1, turn_2_3_count: t23, turn_4_plus_count: t4p, tail_turn_share_bps: ratio_bps(tail_turns, total_turns),
        delegated_1turn_bps: (del_t > 0).then(|| ratio_bps(del_1, del_t)),
        monolithic_1turn_bps: (mono_t > 0).then(|| ratio_bps(mono_1, mono_t)),
        retry_rate_bps: ratio_bps(retried_n, settled_len), escalation_rate_bps: ratio_bps(escal_n, settled_len),
        limit_hit_rate_bps: ratio_bps(lim_n, settled_len), intervention_rate_bps: ratio_bps(intr_n, settled_len),
        retry_token_share_bps: (tot_tok > 0).then(|| ratio_bps(ret_tok, tot_tok)),
        median_queue_wait_secs: median_u64(&mut waits), shadow_predictions: sh_pred, shadow_matched: sh_match,
        shadow_match_pass_bps: (sm_v > 0).then(|| ratio_bps(sm_p, sm_v)),
        shadow_override_pass_bps: (so_v > 0).then(|| ratio_bps(so_p, so_v)),
        brier_score_micro: (brier_n > 0).then(|| u64::try_from(brier_sum.saturating_add((brier_n as u128) / 2) / (brier_n as u128)).unwrap_or(u64::MAX)),
        model_scorecard, top_evidence_gaps,
    }
}

/// Infer canonical provider name from a normalized model string when not explicitly present.
#[must_use]
pub fn infer_provider_from_model(model: &str) -> &'static str {
    const RULES: &[(&str, &[&str], &[&str])] = &[
        ("claude", &["claude", "opus", "sonnet", "haiku", "fable"], &[]),
        ("antigravity", &["gemini", "neon", "helium", "hydrogen", "carbon"], &[]),
        ("grok", &["grok"], &[]),
        ("codex", &["gpt", "codex", "luna", "terra", "sol", "astra"], &["o1", "o3", "o4"]),
    ];
    let m = model.trim().to_ascii_lowercase();
    RULES.iter().find(|&&(_, subs, prefs)| subs.iter().any(|s| m.contains(s)) || prefs.iter().any(|p| m.starts_with(p))).map_or("unknown", |r| r.0)
}

/// Returns distance-1 complexity/difficulty neighbor keys for a bucket (`family/C/D`).
#[must_use]
pub fn neighbor_bucket_keys(family: &str, complexity: u8, difficulty: u8) -> Vec<String> {
    let f = family.trim();
    let mut keys = Vec::with_capacity(4);
    if complexity > 1 { keys.push(format!("{f}/{}/{}", complexity - 1, difficulty)); }
    if complexity < 5 { keys.push(format!("{f}/{}/{}", complexity + 1, difficulty)); }
    if difficulty > 1 { keys.push(format!("{f}/{}/{}", complexity, difficulty - 1)); }
    if difficulty < 5 { keys.push(format!("{f}/{}/{}", complexity, difficulty + 1)); }
    keys
}

fn score_candidates(candidates: &[CandidateEvidence], headroom: &[ProviderHeadroom]) -> Vec<ScoredCandidate> {
    let mut scored: Vec<ScoredCandidate> = candidates.iter().map(|c| {
        let pass_bps = laplace_pass_bps(c.passed, c.starts);
        let miss_bps = BPS_SCALE.saturating_sub(pass_bps);
        let ecta = if let Some(tpa) = c.tokens_per_accept {
            Some(expected_cost_through_acceptance(tpa, 0, 0, c.intervention_rate_bps))
        } else {
            match (c.first_call_tokens, c.mean_followup_tokens) {
                (Some(first), Some(followup)) => Some(expected_cost_through_acceptance(first, miss_bps, followup, c.intervention_rate_bps)),
                _ => None,
            }
        };
        let hold_reason = if let Some(ref h) = c.hold { Some(h.clone()) }
            else if let Some(ch) = provider_capacity_hold(&c.provider, headroom) { Some(ch.into()) }
            else if c.model.is_empty() || c.model == "unknown" || c.effort.is_empty() || c.effort == "unknown" { Some("unknown_setting".into()) }
            else if c.starts < MIN_STARTS { Some("sparse_evidence".into()) }
            else if !meets_quality_floor(c.passed, c.starts) { Some("below_quality_floor".into()) }
            else if ecta.is_none() { Some("incomplete_telemetry".into()) }
            else { None };
        ScoredCandidate {
            provider: c.provider.clone(), model: c.model.clone(), effort: c.effort.clone(),
            starts: c.starts, passed: c.passed, estimated_pass_bps: pass_bps, ecta_tokens: ecta,
            eligible: hold_reason.is_none(), hold_reason,
        }
    }).collect();
    scored.sort_by(|a, b| {
        b.eligible.cmp(&a.eligible)
            .then_with(|| a.ecta_tokens.unwrap_or(u64::MAX).cmp(&b.ecta_tokens.unwrap_or(u64::MAX)))
            .then_with(|| b.estimated_pass_bps.cmp(&a.estimated_pass_bps))
            .then_with(|| b.starts.cmp(&a.starts))
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.effort.cmp(&b.effort))
    });
    scored
}

fn provider_capacity_hold(provider: &str, headroom: &[ProviderHeadroom]) -> Option<&'static str> {
    if provider.is_empty() || provider == "unknown" || headroom.is_empty() { return None; }
    let row = headroom.iter().find(|h| h.provider.eq_ignore_ascii_case(provider))?;
    if !row.available { return Some("provider_unavailable"); }
    if row.capped || row.remaining_pct.is_some_and(|rem| rem <= CAPACITY_RESERVE_PCT) { return Some("capacity_reserve"); }
    None
}

fn dominant_hold_reason(scored: &[ScoredCandidate]) -> Option<String> {
    for target in ["capacity_reserve", "below_quality_floor", "incomplete_telemetry", "sparse_evidence"] {
        if scored.iter().any(|c| c.hold_reason.as_deref() == Some(target)) { return Some(target.into()); }
    }
    scored.first().and_then(|c| c.hold_reason.clone())
}

const fn sample_confidence_bps(starts: u64) -> u32 {
    if starts >= 30 { 9_500 } else if starts >= 15 { 8_500 } else if starts >= 10 { 7_500 } else if starts >= MIN_STARTS { 6_500 } else { 3_000 }
}

pub(crate) const fn div_round_u64(num: u64, den: u64) -> u64 {
    if den == 0 { return 0; }
    let r = (num as u128).saturating_add((den as u128) / 2) / (den as u128);
    if r > u64::MAX as u128 { u64::MAX } else { r as u64 }
}

fn median_u64(vals: &mut [u64]) -> Option<u64> {
    if vals.is_empty() { return None; }
    vals.sort_unstable();
    let mid = vals.len() / 2;
    Some(if vals.len() % 2 == 1 { vals[mid] } else { ((vals[mid - 1] as u128 + vals[mid] as u128) / 2) as u64 })
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool { needles.iter().any(|n| haystack.contains(n)) }

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn laplace_pass_bps_bounded() {
        let (passed, starts): (u64, u64) = (kani::any(), kani::any());
        let bps = laplace_pass_bps(passed, starts);
        // With nothing accepted, 1 / (starts + 2) rounds to 0 from 19,999 starts on.
        assert!(bps <= BPS_SCALE && (bps > 0 || starts >= 19_999));
    }

    #[kani::proof]
    fn ratio_bps_bounded() {
        let (num, den): (u64, u64) = (kani::any(), kani::any());
        let bps = ratio_bps(num, den);
        assert!(bps <= BPS_SCALE && (den != 0 || bps == 0));
    }

    #[kani::proof]
    fn ecta_never_panics_and_monotonic_with_first_tokens() {
        let (a, b, miss_bps, followup, int_bps): (u64, u64, u32, u64, u32) = (kani::any(), kani::any(), kani::any(), kani::any(), kani::any());
        kani::assume(a <= b);
        assert!(expected_cost_through_acceptance(a, miss_bps, followup, int_bps) <= expected_cost_through_acceptance(b, miss_bps, followup, int_bps));
    }

    #[kani::proof]
    fn quality_floor_matches_boundary() {
        let (passed, starts): (u64, u64) = (kani::any(), kani::any());
        kani::assume(starts <= 10_000 && passed <= starts);
        assert_eq!(meets_quality_floor(passed, starts), (passed + 1) * 10_000 >= (starts + 2) * (MIN_PASS_BPS as u64));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_bucket(family: &str, operation: &str, c: u8, d: u8, role: &str, sources: &str) -> BucketSpec {
        BucketSpec { family: family.into(), operation: operation.into(), complexity: c, difficulty: d, role: role.into(), sources: sources.into() }
    }

    #[test]
    fn laplace_and_ecta_math_is_exact() {
        assert_eq!(laplace_pass_bps(6, 7), 7_778);
        assert!(meets_quality_floor(6, 7));
        assert_eq!(laplace_pass_bps(4, 8), 5_000);
        assert!(!meets_quality_floor(4, 8));
        assert_eq!(expected_cost_through_acceptance(10_000, 2_500, 20_000, 5_000), 15_750);
        assert_eq!(expected_cost_through_acceptance(12_000, 0, 0, 0), 12_000);
    }

    #[test]
    fn classifies_horizon_shapes_from_pre_execution_inputs() {
        let val = make_bucket("validation", "validate", 2, 2, "standalone", "single");
        let p_local = classify_horizon(&val, &classify_prompt_shape("Of 54 records, 4 are missing. How many are present?", false, 0));
        assert_eq!((p_local.queue_strategy, p_local.horizon_class), (QueueStrategy::LocalDeterministicFirst, HorizonClass::Atomic));
        let p_cons = classify_horizon(&val, &classify_prompt_shape("Please drop table users in delete production db", false, 0));
        assert_eq!((p_cons.horizon_class, p_cons.queue_strategy), (HorizonClass::Consequential, QueueStrategy::ManualGate));
        let long_s = classify_prompt_shape("1. Inspect schema across multiple repos\n2. Reconcile models\n3. Migrate pipeline\n4. Run cargo test", false, 0);
        let p_long = classify_horizon(&make_bucket("build", "transform", 3, 3, "coordinator", "join"), &long_s);
        assert_eq!((p_long.horizon_class, p_long.queue_strategy, p_long.checkpoint_turn_budget), (HorizonClass::LongHorizon, QueueStrategy::DecomposeCoordinator, 4));
        let p_child = classify_horizon(&make_bucket("build", "transform", 1, 1, "delegated", "single"), &classify_prompt_shape("Fix the typo in src/foo.rs and run cargo test", true, 0));
        assert_eq!((p_child.horizon_class, p_child.checkpoint_turn_budget), (HorizonClass::Atomic, 2));
    }

    #[test]
    fn route_task_respects_quality_floor_capacity_and_ecta() {
        let bucket = make_bucket("validation", "validate", 1, 1, "standalone", "single");
        let shape = classify_prompt_shape("Validate schema compliance and assert pass", false, 0);
        let cands = vec![
            CandidateEvidence { provider: "codex".into(), model: "gpt-6-luna".into(), effort: "low".into(), starts: 7, passed: 6, first_call_tokens: Some(11_855), mean_followup_tokens: Some(12_783), tokens_per_accept: Some(13_681), intervention_rate_bps: 0, retry_rate_bps: 1_429, hold: None },
            CandidateEvidence { provider: "claude".into(), model: "claude-opus".into(), effort: "high".into(), starts: 7, passed: 7, first_call_tokens: Some(25_000), mean_followup_tokens: Some(0), tokens_per_accept: Some(25_000), intervention_rate_bps: 0, retry_rate_bps: 0, hold: None },
        ];
        let ok_hr = vec![
            ProviderHeadroom { provider: "codex".into(), remaining_pct: Some(60), capped: false, available: true },
            ProviderHeadroom { provider: "claude".into(), remaining_pct: Some(80), capped: false, available: true },
        ];
        let d1 = route_task(&bucket, &shape, &cands, &[], &[], &ok_hr);
        assert_eq!((d1.evidence_tier, d1.recommended_model.as_deref(), d1.hold_reason), (EvidenceTier::ExactScope, Some("gpt-6-luna"), None));
        let low_codex = vec![
            ProviderHeadroom { provider: "codex".into(), remaining_pct: Some(4), capped: false, available: true },
            ProviderHeadroom { provider: "claude".into(), remaining_pct: Some(80), capped: false, available: true },
        ];
        assert_eq!(route_task(&bucket, &shape, &cands, &[], &[], &low_codex).recommended_model.as_deref(), Some("claude-opus"));

        // Non-zero intervention rate penalizes tokens_per_accept rather than falling through to first_call_tokens.
        let mut with_int = cands[0].clone();
        (with_int.tokens_per_accept, with_int.first_call_tokens, with_int.intervention_rate_bps) = (Some(20_000), Some(5_000), 5_000);
        assert_eq!(score_candidates(&[with_int], &ok_hr)[0].ecta_tokens, Some(21_000));
    }

    #[test]
    fn active_control_triggers_checkpoint_spec_tighten_and_circuit_break() {
        let base = ActiveTaskMetrics { task_id: 1, state: "running".into(), horizon_class: HorizonClass::LongHorizon, checkpoint_turn_budget: 4, attempts: 1, turns: 2, human_interventions: 0, checks_failed: 0, checks_passed: 0, limit_hits: 0, currently_limited: false, child_count: 0, active_seconds: 120 };
        assert_eq!(evaluate_active_control(&base).signal, ControlSignal::Nominal);
        let mut cp = base.clone(); cp.turns = 4;
        let d_cp = evaluate_active_control(&cp);
        assert_eq!((d_cp.signal, d_cp.checkpoint_due), (ControlSignal::CheckpointDue, true));
        let mut spec = base.clone(); spec.human_interventions = 2;
        assert_eq!(evaluate_active_control(&spec).signal, ControlSignal::TightenSpecFirst);
        let mut cb = base.clone(); cb.attempts = 3;
        assert_eq!(evaluate_active_control(&cb).signal, ControlSignal::CircuitBreak);
        let mut lim = base; lim.currently_limited = true; lim.limit_hits = 1;
        assert_eq!(evaluate_active_control(&lim).signal, ControlSignal::SwitchCapacity);
    }

    #[test]
    fn compute_insights_tracks_tail_and_brier_calibration() {
        let ep1 = TelemetryEpisode {
            schema_version: 1, event_kind: "task_settled".into(), project_hash: "abc".into(), task_id: 1, recorded_at_secs: 1_700_000_000,
            family: "validation".into(), operation: "validate".into(), complexity: 2, difficulty: 2, role: "delegated".into(), sources: "single".into(),
            horizon_class: HorizonClass::Atomic, queue_strategy: QueueStrategy::StandaloneDirect, word_bucket: 1, has_acceptance_cue: true, has_parent: true,
            provider: "codex".into(), requested_model: Some("gpt-6-luna".into()), served_model: Some("gpt-6-luna".into()), effort: Some("low".into()),
            attempts: 1, turns: 1, queue_wait_secs: Some(5), active_secs: Some(30), elapsed_secs: Some(35), tokens_total: Some(12_000), tokens_fresh: Some(2_000),
            quota_delta_bps: Some(10), checks_passed: 1, files_changed: Some(2), insertions: Some(20), deletions: Some(5),
            resolution: "finished".into(), verdict: Some("pass".into()), checkpoint_turn_budget: 2,
            predicted_model: Some("gpt-6-luna".into()), predicted_effort: Some("low".into()), predicted_pass_bps: Some(8_000), matched_recommendation: Some(true),
            ..Default::default()
        };
        let mut ep2 = ep1.clone();
        ep2.task_id = 2; ep2.has_parent = false; ep2.role = "coordinator".into(); ep2.turns = 5; ep2.attempts = 2;
        ep2.tokens_total = Some(48_000); ep2.verdict = Some("fail".into()); ep2.predicted_pass_bps = Some(5_000); ep2.matched_recommendation = Some(false);
        let ins = compute_insights(&[ep1.clone(), ep2.clone()]);
        assert_eq!((ins.settled_episodes, ins.turn_1_count, ins.turn_4_plus_count, ins.tail_turn_share_bps), (2, 1, 1, 8_333));
        assert_eq!((ins.delegated_1turn_bps, ins.monolithic_1turn_bps, ins.retry_token_share_bps, ins.brier_score_micro), (Some(10_000), Some(0), Some(8_000), Some(145_000)));
        // 1 of 3 unreviewed (33%) must not falsely trigger >=50% grading prompt.
        let mut ep3 = ep1.clone(); ep3.task_id = 3; ep3.verdict = None;
        // Ungraded work is told apart by the board's own record, and that never becomes a grade.
        let mut ep4 = ep3.clone(); ep4.task_id = 4; ep4.checks_failed = 1;
        let mut ep5 = ep3.clone(); ep5.task_id = 5;
        let mut again = ep5.clone(); again.event_kind = "task_requeued".into();
        let ins = compute_insights(&[ep3.clone(), ep4, ep5, again]);
        assert_eq!((ins.ungraded_clean, ins.ungraded_trouble, ins.verdict_episodes), (1, 2, 0));
        assert_eq!((ins.checks_passed, ins.checks_failed, ins.model_scorecard[0].trouble), (2, 1, 2));
        assert!(!compute_insights(&[ep1, ep2, ep3]).top_evidence_gaps[0].next_step.starts_with("Grade pending"));
    }
}
