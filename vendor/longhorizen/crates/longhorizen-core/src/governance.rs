//! Pure zero-I/O paired experiment governance, promotion gate, and pilot budget checks.
//!
//! All numeric calculations use exact checked integer arithmetic (`u64`, `u128`, `i128`)
//! with zero floating-point operations.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::canonical_json::digest_value;
use crate::error::CoreError;
use crate::ledger::Attempt;
use crate::types::{AttemptState, Cohort, MAX_AGE_SECS, POLICY, Sha256Hex, Verdict};

/// Canonical side labels for paired evaluations.
pub const SIDES: [&str; 2] = ["baseline", "candidate"];
/// Minimum complete paired objectives required for promotion review.
pub const MIN_PAIRS: u64 = 30;
/// Minimum independent source groups required for promotion review.
pub const MIN_SOURCE_GROUPS: u64 = 2;
/// Quality non-inferiority margin in basis points (`200` = `0.02`).
pub const QUALITY_MARGIN_BPS: u32 = 200;
/// Quality non-inferiority margin in micro-units (`20_000` = `0.02`).
pub const QUALITY_MARGIN_MICRO: i64 = 20_000;
/// Minimum required token saving in basis points (`1_000` = `10%`).
pub const MIN_SAVING_BPS: i32 = 1_000;
/// Paired z-score numerator scaled by `10_000` (`22_414` = `2.2414`).
const PAIRED_Z_NUM: u128 = 22_414;
/// Half of [`PAIRED_Z_NUM`] (exact integer because `22_414` is even).
const PAIRED_Z_HALF: u128 = 11_207;
/// Squared scale factor (`10_000 * 10_000`).
const PAIRED_Z_DEN2: u128 = 100_000_000;
/// Squared paired z-score numerator (`PAIRED_Z_NUM * PAIRED_Z_NUM`).
const PAIRED_Z2_NUM: u128 = 502_387_396;
/// Exact half of [`PAIRED_Z2_NUM`].
const PAIRED_Z2_HALF: u128 = 251_193_698;
/// Exact quarter of [`PAIRED_Z2_NUM`].
const PAIRED_Z2_QUARTER: u128 = 125_596_849;
/// Minimum capacity percentage exclusive threshold (`capacity > 5`).
pub const MIN_CAPACITY_EXCLUSIVE: u8 = 5;
/// Number of deterministic bootstrap resamples used when `n >= MIN_PAIRS`.
const BOOTSTRAP_RESAMPLES: usize = 1_000;
/// Maximum pair count accepted by [`quality_bounds`] to prevent `u128` overflow.
const MAX_QUALITY_N: u64 = 1_000_000_000;

const _: () = assert!(PAIRED_Z_HALF * 2 == PAIRED_Z_NUM);
const _: () = assert!(PAIRED_Z_NUM * PAIRED_Z_NUM == PAIRED_Z2_NUM);
const _: () = assert!(PAIRED_Z2_HALF * 2 == PAIRED_Z2_NUM);
const _: () = assert!(PAIRED_Z_HALF * PAIRED_Z_HALF == PAIRED_Z2_QUARTER);
const _: () = assert!(MIN_PAIRS == 30);

/// Returns the `(model, effort)` setting tuple for an [`Attempt`].
pub fn setting(attempt: &Attempt) -> (&str, &str) {
    (attempt.model.as_str(), attempt.effort.as_str())
}

/// Returns `true` if any retry in `history` changed `model`, `effort`, or `profile`.
pub fn changed_retry(history: &[Attempt]) -> bool {
    let Some(first) = history.first() else {
        return false;
    };
    history[1..]
        .iter()
        .any(|a| a.model != first.model || a.effort != first.effort || a.profile != first.profile)
}

/// Returns `true` if `value` is a strictly 64-character lowercase SHA-256 hex digest.
pub fn valid_digest(value: &str) -> bool {
    Sha256Hex::parse_hex(value).is_ok()
}

/// Full governance metadata for a single attempt record matching `governance.py`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GovernanceAttempt {
    /// Attempt sequence identifier.
    pub attempt: i64,
    /// Task key.
    pub task: String,
    /// Cohort label (e.g., `"live"`).
    pub cohort: Cohort,
    /// Attempt lifecycle state.
    pub state: AttemptState,
    /// Optional review verdict.
    pub verdict: Option<Verdict>,
    /// True if this row represents a secondary ref/follow-up rather than primary assignment.
    pub is_ref: bool,
    /// Optional paired series name.
    pub series: Option<String>,
    /// Optional side (`"baseline"` or `"candidate"`).
    pub side: Option<String>,
    /// Whether separate worker sessions are required.
    pub separate_workers: bool,
    /// Coordinator/registrar actor identity.
    pub registrar: String,
    /// Assigned worker identity, if claimed.
    pub worker: Option<String>,
    /// Reviewer identity, if reviewed.
    pub reviewer: Option<String>,
    /// Workers who previously claimed and released this assignment.
    pub released_workers: Vec<String>,
    /// Whether the assignment has been claimed.
    pub claimed: bool,
    /// Whether a submission exists.
    pub submitted: bool,
    /// Optional parent objective identifier.
    pub objective: Option<String>,
    /// Optional source group identifier.
    pub source_group: Option<String>,
    /// Optional lowercase SHA-256 input digest.
    pub input_digest: Option<String>,
    /// Tags on this task.
    pub tags: Vec<String>,
    /// Risk label (`"low"`, `"high"`, `"unknown"`).
    pub risk: String,
    /// Scope classification fields.
    pub family: String,
    /// Complexity score (`1..=5`).
    pub complexity: u8,
    /// Difficulty score (`1..=5`).
    pub difficulty: u8,
    /// Operation label.
    pub operation: Option<String>,
    /// Role label.
    pub role: Option<String>,
    /// Sources label.
    pub sources: Option<String>,
    /// Profile label.
    pub profile: String,
    /// Model identifier.
    pub model: String,
    /// Effort identifier.
    pub effort: String,
    /// Optional method label.
    pub method: Option<String>,
    /// Optional reused procedure reference.
    pub reuse: Option<String>,
    /// Optional acceptance criteria text.
    pub acceptance: Option<String>,
    /// Canonicalized extra context key (source_count/contract_version/harness_version/tools/rubric/reversible).
    pub context_key: Option<String>,
    /// Start timestamp in Unix epoch seconds.
    pub started_epoch: Option<i64>,
    /// Total tokens measured on this attempt.
    pub tokens: Option<u64>,
    /// Uncached fresh tokens measured on this attempt.
    pub fresh: Option<u64>,
    /// Duration measured on this attempt in milliseconds.
    pub duration_ms: Option<u64>,
    /// Review effort in seconds.
    pub review_seconds: Option<u64>,
    /// Explicit independent critical assessment (`None` = unassessed).
    pub critical: Option<bool>,
    /// Whether the task was reopened.
    pub reopened: bool,
    /// Optional defect label (e.g., `"unsafe-sharing:..."`).
    pub defect: Option<String>,
    /// Optional pilot policy version that authorized this attempt.
    pub pilot_version: Option<u64>,
}

impl GovernanceAttempt {
    /// Returns `true` if this attempt passed without critical or reopened flags.
    pub const fn is_accepted(&self) -> bool {
        matches!(self.verdict, Some(Verdict::Pass))
            && !matches!(self.critical, Some(true))
            && !self.reopened
    }

    /// Returns `true` if any tag equals `"holdout"`.
    pub fn is_holdout(&self) -> bool {
        self.tags.iter().any(|t| t == "holdout")
    }
}

/// Checks whether a paired history exhibits drift in `model`, `effort`, `profile`, `method`, or `reuse`.
pub fn changed_retry_meta(history: &[GovernanceAttempt]) -> bool {
    let Some(first) = history.first() else {
        return false;
    };
    history[1..].iter().any(|a| {
        a.model != first.model
            || a.effort != first.effort
            || a.profile != first.profile
            || a.method != first.method
            || a.reuse != first.reuse
    })
}

/// Evaluates whether blind review of `target_task` must be held for separate-worker isolation.
///
/// Mirrors `governance.py:review_hold`.
pub fn review_hold(
    attempts: &[GovernanceAttempt],
    target_task: &str,
    actor: Option<&str>,
) -> Option<&'static str> {
    let Some(first) = attempts.iter().find(|a| a.task == target_task) else {
        return Some("Target task not found");
    };
    if !first.separate_workers {
        return None;
    }
    let Some(actor_id) = actor.filter(|s| !s.trim().is_empty()) else {
        return Some("Identify the reviewing session");
    };
    let pair: Vec<&GovernanceAttempt> = attempts
        .iter()
        .filter(|a| a.series == first.series && a.objective == first.objective && !a.is_ref)
        .collect();
    let actor_involved = pair.iter().any(|a| {
        a.registrar == actor_id
            || a.worker.as_deref() == Some(actor_id)
            || a.released_workers.iter().any(|w| w == actor_id)
    });
    if actor_involved {
        return Some("An independent session must review both sides");
    }
    if pair.len() != 2 || !pair.iter().all(|a| a.submitted) {
        return Some("Both workers must submit before blind review");
    }
    None
}

/// Confidence interval bounds on paired quality difference, expressed in micro-units (`10^-6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityBounds {
    /// Lower bound in micro-units (`-20_000` corresponds to `-0.02`).
    pub lower_micro: i64,
    /// Upper bound in micro-units.
    pub upper_micro: i64,
}

/// Exact integer paired Wilson difference bounds matching `governance.py:quality_bounds`.
pub fn quality_bounds(n: u64, wins: u64, losses: u64) -> Result<QualityBounds, CoreError> {
    if n == 0 || n > MAX_QUALITY_N || wins > n || losses > n {
        return Err(CoreError::invalid_field(
            "quality_bounds",
            "expected 1 <= n <= 1_000_000_000 and wins, losses <= n",
        ));
    }
    let b_low_w = wilson_bound_micro(n, wins, false)?;
    let b_high_l = wilson_bound_micro(n, losses, true)?;
    let b_high_w = wilson_bound_micro(n, wins, true)?;
    let b_low_l = wilson_bound_micro(n, losses, false)?;
    let lower_micro = b_low_w
        .checked_sub(b_high_l)
        .ok_or(CoreError::Overflow("quality_bounds::lower"))?;
    let upper_micro = b_high_w
        .checked_sub(b_low_l)
        .ok_or(CoreError::Overflow("quality_bounds::upper"))?;
    Ok(QualityBounds {
        lower_micro,
        upper_micro,
    })
}

/// Sample-size plan matching `governance.py:sample_plan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SamplePlan {
    /// Minimum required complete pairs (`30`).
    pub minimum_pairs: u64,
    /// Minimum required independent source groups (`2`).
    pub minimum_source_groups: u64,
    /// Non-inferiority quality margin in basis points (`200` = `0.02`).
    pub quality_margin_bps: u32,
    /// Lower bound at `(MIN_PAIRS, 0, 0)` in micro-units (`10^-6`).
    pub all_ties_lower_micro: i64,
    /// Pair count threshold for all-ties non-inferiority (`247`).
    pub all_ties_quality_threshold: u64,
}

/// Returns the static sample plan constants derived with exact integer math.
pub fn sample_plan() -> SamplePlan {
    let lower = quality_bounds(MIN_PAIRS, 0, 0)
        .map(|b| b.lower_micro)
        .unwrap_or(-1_000_000);
    // int(PAIRED_Z^2 * (1 / 0.02 - 1)) + 1 = floor(PAIRED_Z2_NUM * 49 / PAIRED_Z_DEN2) + 1 = 247.
    let threshold = u64::try_from((PAIRED_Z2_NUM * 49) / PAIRED_Z_DEN2 + 1).unwrap_or(247);
    SamplePlan {
        minimum_pairs: MIN_PAIRS,
        minimum_source_groups: MIN_SOURCE_GROUPS,
        quality_margin_bps: QUALITY_MARGIN_BPS,
        all_ties_lower_micro: lower,
        all_ties_quality_threshold: threshold,
    }
}

/// One objective pair entry in a [`CompareSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparePairSpec {
    /// Source group identifier.
    pub group: String,
    /// Baseline task name.
    pub baseline: String,
    /// Candidate task name.
    pub candidate: String,
    /// Explicit pair-level critical flag (`Some(false)` required for eligibility).
    pub critical: Option<bool>,
}

/// Paired comparison specification passed to [`compare_gate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareSpec {
    /// Optional registered series name.
    pub series: Option<String>,
    /// Non-empty list of objective pairs.
    pub pairs: Vec<ComparePairSpec>,
}

/// Result of [`compare_gate`], using exact integer units throughout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareGateResult {
    /// Active routing policy identifier.
    pub policy: String,
    /// Latest ledger sequence included.
    pub through: i64,
    /// Total registered pairs in `spec`.
    pub registered_pairs: u64,
    /// Complete reviewed pairs included in statistics.
    pub complete_pairs: u64,
    /// Unfinished or environment-blocked pairs.
    pub unfinished_pairs: u64,
    /// Pairs with two separately claimed sessions and independent review.
    pub separately_claimed_pairs: u64,
    /// Pairs with changed settings/method/profile/reuse on retry.
    pub changed_retry_pairs: u64,
    /// Pairs missing explicit critical assessment.
    pub missing_assessment: u64,
    /// Additional complete pairs needed to reach [`MIN_PAIRS`].
    pub minimum_more_pairs: u64,
    /// Static sample-plan reference values.
    pub sample_plan: SamplePlan,
    /// Runtime digest string recorded with the gate evaluation.
    pub runtime: String,
    /// Earliest evidence expiration epoch seconds (`min_started + MAX_AGE_SECS`).
    pub evidence_expires_epoch: Option<i64>,
    /// Count of distinct source groups across pairs.
    pub source_groups: u64,
    /// True iff zero hold reasons apply.
    pub eligible_for_review: bool,
    /// Sorted hold reasons blocking promotion review.
    pub holds: Vec<String>,
    /// Deterministic SHA-256 manifest digest.
    pub manifest: String,
    /// Total fresh tokens `[baseline, candidate]`, when complete.
    pub fresh_input: Option<[u64; 2]>,
    /// Total review seconds `[baseline, candidate]`, when complete.
    pub review_seconds: Option<[u64; 2]>,
    /// Baseline `(model, effort)`, when uniform.
    pub baseline: Option<(String, String)>,
    /// Candidate `(model, effort)`, when uniform.
    pub candidate: Option<(String, String)>,
    /// Mean paired quality change in micro-units (`(b - a) / n * 1_000_000`).
    pub quality_change_micro: Option<i64>,
    /// Paired Wilson quality difference interval in micro-units.
    pub estimated_quality_interval: Option<QualityBounds>,
    /// Rescue count (baseline failed, candidate passed).
    pub rescues: Option<u64>,
    /// Regression count (baseline passed, candidate failed).
    pub regressions: Option<u64>,
    /// Tie count.
    pub ties: Option<u64>,
    /// Maximum single-task total tokens across observed pairs.
    pub peak_tokens: Option<u64>,
    /// Accepted counts `[baseline, candidate]`.
    pub accepted: Option<[u64; 2]>,
    /// Measured cost saving in basis points (`1_000` = `10%`).
    pub saving_bps: Option<i32>,
    /// Bootstrap 95% interval for cost saving in basis points (when `n >= MIN_PAIRS`).
    pub estimated_saving_interval_bps: Option<(i32, i32)>,
    /// Upper-tail p95 duration in milliseconds `[baseline, candidate]`.
    pub p95_duration_ms: Option<[u64; 2]>,
}

type PairObservation = (bool, u64, u64, bool, u64, u64);

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ScopeTuple {
    family: String,
    complexity: u8,
    difficulty: u8,
    operation: Option<String>,
    role: Option<String>,
    sources: Option<String>,
    profile: String,
    base_model: String,
    base_effort: String,
    cand_model: String,
    cand_effort: String,
}

/// Evaluates paired promotion-gate eligibility matching `governance.py:compare_gate`.
pub fn compare_gate(
    histories: &[Vec<GovernanceAttempt>],
    spec: &CompareSpec,
    now_secs: i64,
    runtime_digest: &str,
    through_seq: i64,
) -> Result<CompareGateResult, CoreError> {
    if spec.pairs.is_empty() {
        return Err(CoreError::invalid_field(
            "pairs",
            "expected a nonempty list of objective pairs",
        ));
    }

    let mut groups: BTreeMap<&str, &[GovernanceAttempt]> = BTreeMap::new();
    for h in histories {
        if let Some(first) = h.first()
            && first.cohort == Cohort::Live
        {
            groups.insert(first.task.as_str(), h.as_slice());
        }
    }

    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut inputs: BTreeSet<&str> = BTreeSet::new();
    let mut sources: BTreeSet<&str> = BTreeSet::new();
    let mut digests: BTreeSet<&str> = BTreeSet::new();
    let mut settings: BTreeSet<ScopeTuple> = BTreeSet::new();
    let mut conds: BTreeSet<Option<&str>> = BTreeSet::new();
    let mut reasons: BTreeSet<String> = BTreeSet::new();

    let mut obs: Vec<PairObservation> = Vec::new();
    let mut fresh_pairs: Vec<[u64; 2]> = Vec::new();
    let mut review_pairs: Vec<[u64; 2]> = Vec::new();
    let mut starts: Vec<i64> = Vec::new();

    let mut missing_ass = 0u64;
    let mut unfinished = 0u64;
    let mut handoffs = 0u64;
    let mut changed = 0u64;

    for pair in &spec.pairs {
        if pair.group.trim().is_empty() {
            return Err(CoreError::invalid_field(
                "pair.group",
                "each pair needs a source group",
            ));
        }
        sources.insert(pair.group.as_str());

        let base_h = groups
            .get(pair.baseline.as_str())
            .copied()
            .filter(|_| seen.insert(pair.baseline.as_str()))
            .ok_or_else(|| {
                CoreError::invalid_field(
                    "pair.baseline",
                    "pair needs two unique recorded live tasks",
                )
            })?;
        let cand_h = groups
            .get(pair.candidate.as_str())
            .copied()
            .filter(|_| seen.insert(pair.candidate.as_str()))
            .ok_or_else(|| {
                CoreError::invalid_field(
                    "pair.candidate",
                    "pair needs two unique recorded live tasks",
                )
            })?;

        let (Some(left), Some(right)) = (base_h.first(), cand_h.first()) else {
            return Err(CoreError::InvalidState(
                "empty task history in pair".to_string(),
            ));
        };

        if left.separate_workers || right.separate_workers {
            let mut workers: BTreeSet<&str> = BTreeSet::new();
            let mut blocked: BTreeSet<&str> = BTreeSet::new();
            for side in [left, right] {
                if let Some(w) = side.worker.as_deref() {
                    workers.insert(w);
                    blocked.insert(w);
                }
                blocked.insert(side.registrar.as_str());
                for rw in &side.released_workers {
                    blocked.insert(rw.as_str());
                }
            }
            let valid_workers = workers.len() == 2
                && left.claimed
                && right.claimed
                && left.separate_workers
                && right.separate_workers;
            let reviewer_blocked = base_h
                .iter()
                .chain(cand_h.iter())
                .any(|a| a.reviewer.as_deref().is_some_and(|r| blocked.contains(r)));
            if !valid_workers || reviewer_blocked {
                reasons.insert("require two claimed sessions and independent review".to_string());
            } else {
                handoffs = handoffs.saturating_add(1);
            }
        }

        let Some(obj) = left.objective.as_deref().filter(|s| !s.is_empty()) else {
            return Err(CoreError::invalid_field(
                "objective",
                "pair must declare objective",
            ));
        };
        if right.objective.as_deref() != Some(obj) {
            return Err(CoreError::invalid_field(
                "objective",
                "pair the same declared objective",
            ));
        }
        if !inputs.insert(obj) {
            return Err(CoreError::invalid_field(
                "objective",
                "an objective may contribute only once",
            ));
        }
        if !same_contract(left, right) {
            return Err(CoreError::invalid_field(
                "contract",
                "pairs must share classification, profile and acceptance criteria",
            ));
        }

        conds.insert(left.context_key.as_deref());

        let series_mismatch = left.series != spec.series
            || right.series != spec.series
            || (spec.series.is_some()
                && (left.side.as_deref() != Some("baseline")
                    || right.side.as_deref() != Some("candidate")));
        if series_mismatch {
            reasons.insert("use the registered series and original settings".to_string());
        }

        let has_missing_crit = base_h
            .iter()
            .chain(cand_h.iter())
            .any(|a| a.critical.is_none());
        if has_missing_crit {
            missing_ass = missing_ass.saturating_add(1);
            reasons.insert("explicit independent critical assessment required".to_string());
        }

        if !left.is_holdout() || !right.is_holdout() || left.risk != "low" || right.risk != "low" {
            reasons.insert("require predeclared low-risk holdouts".to_string());
        }

        let crit_or_reopen = base_h
            .iter()
            .chain(cand_h.iter())
            .any(|a| matches!(a.critical, Some(true)) || a.reopened)
            || pair.critical != Some(false);
        if crit_or_reopen {
            reasons.insert("critical regression or missing assessment".to_string());
        }

        if pair.group == "unknown"
            || left.source_group.as_deref() != Some(pair.group.as_str())
            || right.source_group.as_deref() != Some(pair.group.as_str())
        {
            reasons.insert("unverified source groups".to_string());
        }

        for side in [left, right] {
            if let Some(st) = side.started_epoch {
                starts.push(st);
                let age = now_secs.checked_sub(st);
                if !age.is_some_and(|a| (0..MAX_AGE_SECS).contains(&a)) {
                    reasons.insert("stale or future comparison".to_string());
                }
            } else {
                reasons.insert("stale or future comparison".to_string());
            }
        }

        let valid_pair_digest = left.input_digest.as_deref().is_some_and(|d| {
            valid_digest(d) && right.input_digest.as_deref() == Some(d) && !digests.contains(d)
        });
        if !valid_pair_digest {
            reasons.insert("need distinct matched input digests".to_string());
        }
        if let Some(d) = left.input_digest.as_deref() {
            digests.insert(d);
        }

        let drift = changed_retry_meta(base_h) || changed_retry_meta(cand_h);
        if drift {
            changed = changed.saturating_add(1);
            reasons.insert("retry changed a registered setting, method or procedure".to_string());
        }

        let fresh_b = sum_opt_u64(base_h.iter().map(|a| a.fresh))?;
        let fresh_c = sum_opt_u64(cand_h.iter().map(|a| a.fresh))?;
        let rev_b = sum_opt_u64(base_h.iter().map(|a| a.review_seconds))?;
        let rev_c = sum_opt_u64(cand_h.iter().map(|a| a.review_seconds))?;
        match (fresh_b, fresh_c, rev_b, rev_c) {
            (Some(fb), Some(fc), Some(rb), Some(rc)) => {
                if !drift {
                    fresh_pairs.push([fb, fc]);
                    review_pairs.push([rb, rc]);
                }
            }
            _ => {
                reasons.insert("incomplete fresh input or review effort".to_string());
            }
        }

        settings.insert(ScopeTuple {
            family: left.family.clone(),
            complexity: left.complexity,
            difficulty: left.difficulty,
            operation: left.operation.clone(),
            role: left.role.clone(),
            sources: left.sources.clone(),
            profile: left.profile.clone(),
            base_model: left.model.clone(),
            base_effort: left.effort.clone(),
            cand_model: right.model.clone(),
            cand_effort: right.effort.clone(),
        });

        let tok_b = sum_opt_u64(base_h.iter().map(|a| a.tokens))?;
        let tok_c = sum_opt_u64(cand_h.iter().map(|a| a.tokens))?;
        let dur_b = sum_opt_u64(base_h.iter().map(|a| a.duration_ms))?;
        let dur_c = sum_opt_u64(cand_h.iter().map(|a| a.duration_ms))?;
        let all_reviewed = base_h
            .iter()
            .chain(cand_h.iter())
            .all(|a| a.state == AttemptState::Reviewed);
        let env_blocked = base_h
            .last()
            .is_some_and(|a| a.verdict == Some(Verdict::Environment))
            || cand_h
                .last()
                .is_some_and(|a| a.verdict == Some(Verdict::Environment));

        if !all_reviewed || tok_b.is_none() || tok_c.is_none() || dur_b.is_none() || dur_c.is_none()
        {
            reasons.insert("incomplete usage or reviews".to_string());
            unfinished = unfinished.saturating_add(1);
        } else if env_blocked {
            reasons.insert("unresolved environment".to_string());
            unfinished = unfinished.saturating_add(1);
        } else if !drift
            && let (Some(tb), Some(tc), Some(db), Some(dc)) = (tok_b, tok_c, dur_b, dur_c)
        {
            let acc_b = base_h.last().is_some_and(GovernanceAttempt::is_accepted);
            let acc_c = cand_h.last().is_some_and(GovernanceAttempt::is_accepted);
            obs.push((acc_b, tb, db, acc_c, tc, dc));
        }
    }

    // Overlap check against non-pair live tasks.
    for (&task, &h) in &groups {
        if seen.contains(task) {
            continue;
        }
        let Some(row) = h.first() else {
            continue;
        };
        let ov = row.objective.as_deref().is_some_and(|o| inputs.contains(o))
            || row
                .input_digest
                .as_deref()
                .is_some_and(|d| digests.contains(d));
        if !row.is_holdout() {
            if ov
                || row
                    .source_group
                    .as_deref()
                    .is_some_and(|g| sources.contains(g))
            {
                reasons
                    .insert("training overlaps held-out sources, inputs or objectives".to_string());
            }
        } else if ov
            || (spec.series.is_some() && row.series == spec.series)
            || (row.series.is_none()
                && settings.iter().any(|s| {
                    s.family == row.family
                        && s.complexity == row.complexity
                        && s.difficulty == row.difficulty
                        && s.operation == row.operation
                        && s.role == row.role
                        && s.sources == row.sources
                        && s.profile == row.profile
                        && ((row.model == s.base_model && row.effort == s.base_effort)
                            || (row.model == s.cand_model && row.effort == s.cand_effort))
                }))
        {
            reasons.insert("omitted holdouts in the compared scope".to_string());
        }
    }

    if settings.len() != 1 {
        reasons.insert("mixed classes or worker pairs".to_string());
    }
    if conds.len() != 1 {
        reasons.insert("mixed methods, contracts or tool environments".to_string());
    }
    let obs_len = u64::try_from(obs.len()).unwrap_or(u64::MAX);
    if (sources.len() as u64) < MIN_SOURCE_GROUPS || obs_len < MIN_PAIRS {
        reasons.insert("need 30 complete paired objectives across two source groups".to_string());
    }

    let fresh_input = if fresh_pairs.is_empty() {
        None
    } else {
        let b = fresh_pairs
            .iter()
            .fold(0u64, |acc, p| acc.saturating_add(p[0]));
        let c = fresh_pairs
            .iter()
            .fold(0u64, |acc, p| acc.saturating_add(p[1]));
        if c > b {
            reasons.insert("fresh_input regression".to_string());
        }
        Some([b, c])
    };
    let review_seconds = if review_pairs.is_empty() {
        None
    } else {
        let b = review_pairs
            .iter()
            .fold(0u64, |acc, p| acc.saturating_add(p[0]));
        let c = review_pairs
            .iter()
            .fold(0u64, |acc, p| acc.saturating_add(p[1]));
        if c > b {
            reasons.insert("review_seconds regression".to_string());
        }
        Some([b, c])
    };

    let (baseline, candidate) = if settings.len() == 1
        && let Some(s) = settings.first()
    {
        if s.base_model == s.cand_model && s.base_effort == s.cand_effort {
            reasons.insert("no distinct routing change".to_string());
        }
        (
            Some((s.base_model.clone(), s.base_effort.clone())),
            Some((s.cand_model.clone(), s.cand_effort.clone())),
        )
    } else {
        (None, None)
    };

    let mut quality_change_micro = None;
    let mut estimated_quality_interval = None;
    let mut rescues = None;
    let mut regressions = None;
    let mut ties = None;
    let mut peak_tokens = None;
    let mut accepted_counts = None;
    let mut saving_bps = None;
    let mut estimated_saving_interval_bps = None;
    let mut p95_duration_ms = None;

    if !obs.is_empty() {
        let mut wins = 0u64;
        let mut losses = 0u64;
        let mut base_acc = 0u64;
        let mut cand_acc = 0u64;
        let mut peak = 0u64;
        for &(ab, tb, _, ac, tc, _) in &obs {
            if ac && !ab {
                wins = wins.saturating_add(1);
            } else if ab && !ac {
                losses = losses.saturating_add(1);
            }
            if ab {
                base_acc = base_acc.saturating_add(1);
            }
            if ac {
                cand_acc = cand_acc.saturating_add(1);
            }
            peak = peak.max(tb).max(tc);
        }
        let iv = quality_bounds(obs_len, wins, losses)?;
        let diff_i128 = i128::from(wins) - i128::from(losses);
        let qc = i64::try_from((diff_i128 * 1_000_000) / i128::from(obs_len))
            .map_err(|_| CoreError::Overflow("quality_change_micro"))?;
        quality_change_micro = Some(qc);
        estimated_quality_interval = Some(iv);
        rescues = Some(wins);
        regressions = Some(losses);
        ties = Some(obs_len.saturating_sub(wins).saturating_sub(losses));
        peak_tokens = Some(peak);
        accepted_counts = Some([base_acc, cand_acc]);

        if iv.lower_micro <= -QUALITY_MARGIN_MICRO {
            reasons.insert("quality advantage or noninferiority uncertain".to_string());
        }

        let gain = compute_saving_bps(&obs);
        saving_bps = gain;
        match gain {
            None => {
                reasons.insert("less than 10 percent measured saving or no passes".to_string());
            }
            Some(g) if g < MIN_SAVING_BPS => {
                reasons.insert("less than 10 percent measured saving or no passes".to_string());
            }
            Some(_) if obs_len >= MIN_PAIRS => {
                let mut state: u64 = 42;
                let mut samples: Vec<i32> = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
                let mut unstable = false;
                for _ in 0..BOOTSTRAP_RESAMPLES {
                    let mut x = 0u128;
                    let mut y = 0u128;
                    let mut c0 = 0u128;
                    let mut c1 = 0u128;
                    for _ in 0..obs.len() {
                        state = splitmix64_next(state);
                        let idx = usize::try_from(state % u64::try_from(obs.len()).unwrap_or(1))
                            .unwrap_or(0);
                        if let Some(&(ab, tb, _, ac, tc, _)) = obs.get(idx) {
                            if ab {
                                x = x.saturating_add(1);
                            }
                            if ac {
                                y = y.saturating_add(1);
                            }
                            c0 = c0.saturating_add(u128::from(tb));
                            c1 = c1.saturating_add(u128::from(tc));
                        }
                    }
                    if let Some(s) = saving_from_totals_bps(x, y, c0, c1) {
                        samples.push(s);
                    } else {
                        unstable = true;
                        break;
                    }
                }
                if unstable || samples.len() != BOOTSTRAP_RESAMPLES {
                    reasons.insert("unstable cost denominator".to_string());
                } else {
                    samples.sort_unstable();
                    let lo = samples[24];
                    let hi = samples[974];
                    estimated_saving_interval_bps = Some((lo, hi));
                    if lo <= 0 {
                        reasons.insert("cost improvement uncertain".to_string());
                    }
                }
            }
            Some(_) => {}
        }

        let p95_idx = (obs.len().saturating_mul(95))
            .div_ceil(100)
            .saturating_sub(1);
        let mut d0: Vec<u64> = obs.iter().map(|r| r.2).collect();
        let mut d1: Vec<u64> = obs.iter().map(|r| r.5).collect();
        d0.sort_unstable();
        d1.sort_unstable();
        let t0 = d0.get(p95_idx).copied().unwrap_or(0);
        let t1 = d1.get(p95_idx).copied().unwrap_or(0);
        p95_duration_ms = Some([t0, t1]);
        if t1 > t0 {
            reasons.insert("slower upper tail".to_string());
        }
    }

    let evidence_expires_epoch = starts
        .iter()
        .min()
        .and_then(|&m| m.checked_add(MAX_AGE_SECS));

    let manifest_payload = json!([
        POLICY,
        runtime_digest,
        through_seq,
        spec.series,
        spec.pairs
            .iter()
            .map(|p| json!({
                "group": p.group,
                "baseline": p.baseline,
                "candidate": p.candidate,
                "critical": p.critical,
            }))
            .collect::<Vec<Value>>(),
    ]);
    let manifest = digest_value(&manifest_payload)?.to_hex();

    let holds: Vec<String> = reasons.into_iter().collect();
    let eligible_for_review = holds.is_empty();
    let reg_pairs = u64::try_from(spec.pairs.len()).unwrap_or(u64::MAX);

    Ok(CompareGateResult {
        policy: POLICY.to_string(),
        through: through_seq,
        registered_pairs: reg_pairs,
        complete_pairs: obs_len,
        unfinished_pairs: unfinished,
        separately_claimed_pairs: handoffs,
        changed_retry_pairs: changed,
        missing_assessment: missing_ass,
        minimum_more_pairs: MIN_PAIRS.saturating_sub(obs_len),
        sample_plan: sample_plan(),
        runtime: runtime_digest.to_string(),
        evidence_expires_epoch,
        source_groups: u64::try_from(sources.len()).unwrap_or(u64::MAX),
        eligible_for_review,
        holds,
        manifest,
        fresh_input,
        review_seconds,
        baseline,
        candidate,
        quality_change_micro,
        estimated_quality_interval,
        rescues,
        regressions,
        ties,
        peak_tokens,
        accepted: accepted_counts,
        saving_bps,
        estimated_saving_interval_bps,
        p95_duration_ms,
    })
}

/// Active or inactive pilot policy record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PilotPolicy {
    /// Policy version sequence number.
    pub version: u64,
    /// Whether the pilot is currently active.
    pub active: bool,
    /// Inactive reason, if not active.
    pub reason: Option<String>,
    /// Algorithm identifier (e.g., `"shadow-3"`).
    pub algorithm: String,
    /// Runtime digest frozen at activation.
    pub runtime: String,
    /// Sequence cutoff frozen at activation.
    pub through: i64,
    /// Expiration timestamp in Unix epoch seconds.
    pub expires_epoch: i64,
    /// Maximum allowed token spend across the pilot.
    pub allowance: u64,
    /// Observed peak tokens required to reserve one task.
    pub peak: u64,
}

/// Outcome of checking whether an active pilot may continue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PilotCheckDecision {
    /// Pilot remains active with exact remaining allowance.
    Active {
        /// Tokens spent across pilot tasks so far.
        spent: u64,
        /// Remaining token allowance (`allowance - spent`).
        remaining: u64,
        /// Count of pilot attempts not yet in `Reviewed` state.
        outstanding: u64,
    },
    /// Pilot must be stopped immediately with this reason.
    Stop {
        /// Rollback trigger reason.
        reason: String,
    },
    /// Pilot is already inactive.
    Inactive {
        /// Inactive reason.
        reason: String,
    },
}

/// Pure pilot continuation/rollback decision matching `governance.py:pilot_check`.
pub fn pilot_check_decision(
    policy: &PilotPolicy,
    pilot_rows: &[GovernanceAttempt],
    evidence_changed_after_through: bool,
    now_secs: i64,
    active_algorithm: &str,
    active_runtime: &str,
) -> PilotCheckDecision {
    if !policy.active {
        return PilotCheckDecision::Inactive {
            reason: policy
                .reason
                .clone()
                .unwrap_or_else(|| "default routing".to_string()),
        };
    }

    let mut spent = 0u64;
    let mut overflowed = false;
    let mut outstanding = 0u64;
    let mut critical_outcome = false;
    let mut incomplete_telemetry = false;
    let mut incomplete_review = false;

    for a in pilot_rows {
        if let Some(t) = a.tokens {
            match spent.checked_add(t) {
                Some(sum) => spent = sum,
                None => overflowed = true,
            }
        }
        if a.state != AttemptState::Reviewed {
            outstanding = outstanding.saturating_add(1);
        }
        let defect_prefix = a
            .defect
            .as_deref()
            .and_then(|d| d.split(':').next())
            .unwrap_or("");
        if matches!(a.critical, Some(true))
            || a.reopened
            || matches!(defect_prefix, "unsafe-sharing" | "duplicate-dispatch")
        {
            critical_outcome = true;
        }
        if a.state != AttemptState::Working
            && (a.tokens.is_none_or(|t| t == 0)
                || a.duration_ms.is_none_or(|d| d == 0)
                || a.fresh.is_none())
        {
            incomplete_telemetry = true;
        }
        if a.state == AttemptState::Reviewed && (a.critical.is_none() || a.review_seconds.is_none())
        {
            incomplete_review = true;
        }
    }

    let stop_reason = if now_secs >= policy.expires_epoch {
        Some("expired")
    } else if policy.algorithm != active_algorithm || policy.runtime != active_runtime {
        Some("policy version changed")
    } else if evidence_changed_after_through {
        Some("supporting evidence changed")
    } else if critical_outcome {
        Some("critical outcome")
    } else if incomplete_telemetry {
        Some("incomplete pilot telemetry")
    } else if incomplete_review {
        Some("incomplete independent pilot review")
    } else if overflowed || spent > policy.allowance {
        Some("pilot allowance exceeded")
    } else {
        None
    };

    if let Some(reason) = stop_reason {
        PilotCheckDecision::Stop {
            reason: reason.to_string(),
        }
    } else {
        PilotCheckDecision::Active {
            spent,
            remaining: policy.allowance.saturating_sub(spent),
            outstanding,
        }
    }
}

/// Checked token budget enforcing `spent + reserved <= allowance`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PilotBudget {
    /// Total approved allowance.
    pub allowance: u64,
    /// Settled tokens already spent.
    pub spent: u64,
    /// Tokens currently reserved for active work.
    pub reserved: u64,
}

/// Reserves `cost` tokens while preserving `spent + reserved <= allowance`.
///
/// Mirrors `governance.py:_pilot_reserve` and the Verus `AllowanceGhost::allocate` invariant.
pub fn pilot_budget_reserve(
    budget: PilotBudget,
    cost: u64,
    outstanding: u64,
    capacity_pct: Option<u8>,
) -> Result<PilotBudget, CoreError> {
    if outstanding != 0 {
        return Err(CoreError::InvalidState(
            "Resolve the previous pilot review or revisit the remaining budget".to_string(),
        ));
    }
    if !capacity_pct.is_some_and(|p| p > MIN_CAPACITY_EXCLUSIVE) {
        return Err(CoreError::InvalidState(
            "Refresh capacity or wait for more allowance".to_string(),
        ));
    }
    let committed = budget
        .spent
        .checked_add(budget.reserved)
        .ok_or(CoreError::Overflow("pilot_budget_reserve::committed"))?;
    if committed > budget.allowance {
        return Err(CoreError::InvalidState(
            "Pilot budget invariant violated: spent + reserved > allowance".to_string(),
        ));
    }
    let new_reserved = budget
        .reserved
        .checked_add(cost)
        .ok_or(CoreError::Overflow("pilot_budget_reserve::reserved"))?;
    let new_committed = budget
        .spent
        .checked_add(new_reserved)
        .ok_or(CoreError::Overflow("pilot_budget_reserve::total"))?;
    if new_committed > budget.allowance {
        return Err(CoreError::InvalidState(
            "Resolve the previous pilot review or revisit the remaining budget".to_string(),
        ));
    }
    Ok(PilotBudget {
        allowance: budget.allowance,
        spent: budget.spent,
        reserved: new_reserved,
    })
}

fn same_contract(a: &GovernanceAttempt, b: &GovernanceAttempt) -> bool {
    a.family == b.family
        && a.complexity == b.complexity
        && a.difficulty == b.difficulty
        && a.operation == b.operation
        && a.role == b.role
        && a.sources == b.sources
        && a.profile == b.profile
        && a.risk == b.risk
        && a.reuse == b.reuse
        && a.context_key == b.context_key
        && a.acceptance == b.acceptance
}

fn sum_opt_u64(iter: impl Iterator<Item = Option<u64>>) -> Result<Option<u64>, CoreError> {
    let mut total = 0u64;
    for item in iter {
        let Some(v) = item else {
            return Ok(None);
        };
        total = total
            .checked_add(v)
            .ok_or(CoreError::Overflow("governance::sum_opt_u64"))?;
    }
    Ok(Some(total))
}

fn wilson_bound_micro(n: u64, s: u64, upper: bool) -> Result<i64, CoreError> {
    let n_u = u128::from(n);
    let s_u = u128::from(s);
    // Radicand = s * (1 - s / n) + z^2 / 4, scaled by Z_DEN^2 = 10^8.
    let term1 = s_u
        .checked_mul(n_u.saturating_sub(s_u))
        .and_then(|v| v.checked_mul(PAIRED_Z_DEN2))
        .ok_or(CoreError::Overflow("wilson_bound_micro::radicand"))?
        / n_u;
    let radicand = term1
        .checked_add(PAIRED_Z2_QUARTER)
        .ok_or(CoreError::Overflow("wilson_bound_micro::radicand_add"))?;
    let root = isqrt_u128(radicand);
    let margin = PAIRED_Z_NUM
        .checked_mul(root)
        .ok_or(CoreError::Overflow("wilson_bound_micro::margin"))?;
    let base = s_u
        .checked_mul(PAIRED_Z_DEN2)
        .and_then(|v| v.checked_add(PAIRED_Z2_HALF))
        .ok_or(CoreError::Overflow("wilson_bound_micro::base"))?;
    let num = if upper {
        base.checked_add(margin)
            .ok_or(CoreError::Overflow("wilson_bound_micro::num_hi"))?
    } else {
        base.saturating_sub(margin)
    };
    let den = n_u
        .checked_mul(PAIRED_Z_DEN2)
        .and_then(|v| v.checked_add(PAIRED_Z2_NUM))
        .ok_or(CoreError::Overflow("wilson_bound_micro::den"))?;
    let micro = mul_div_round_u128(num, 1_000_000, den)?;
    i64::try_from(micro).map_err(|_| CoreError::Overflow("wilson_bound_micro::i64"))
}

fn isqrt_u128(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let shift = (128u32.saturating_sub(n.leading_zeros())).div_ceil(2);
    let mut x = 1u128 << shift;
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

fn mul_div_round_u128(a: u128, b: u128, den: u128) -> Result<u128, CoreError> {
    if den == 0 {
        return Err(CoreError::Overflow("mul_div_round_u128::zero"));
    }
    if let Some(prod) = a.checked_mul(b) {
        return Ok(prod.saturating_add(den / 2) / den);
    }
    // Split a = q * den + r to avoid overflow.
    let q = a / den;
    let r = a % den;
    let q_part = q
        .checked_mul(b)
        .ok_or(CoreError::Overflow("mul_div_round_u128::q"))?;
    let r_part = r
        .checked_mul(b)
        .ok_or(CoreError::Overflow("mul_div_round_u128::r"))?;
    q_part
        .checked_add(r_part.saturating_add(den / 2) / den)
        .ok_or(CoreError::Overflow("mul_div_round_u128::sum"))
}

fn compute_saving_bps(obs: &[PairObservation]) -> Option<i32> {
    let mut x = 0u128;
    let mut y = 0u128;
    let mut c0 = 0u128;
    let mut c1 = 0u128;
    for &(ab, tb, _, ac, tc, _) in obs {
        if ab {
            x = x.saturating_add(1);
        }
        if ac {
            y = y.saturating_add(1);
        }
        c0 = c0.saturating_add(u128::from(tb));
        c1 = c1.saturating_add(u128::from(tc));
    }
    saving_from_totals_bps(x, y, c0, c1)
}

fn saving_from_totals_bps(x: u128, y: u128, c0: u128, c1: u128) -> Option<i32> {
    if x == 0 || y == 0 || c0 == 0 {
        return None;
    }
    let den = c0.checked_mul(y)?;
    let num = c1.checked_mul(x)?;
    let ratio_bps = mul_div_round_u128(num, 10_000, den).ok()?;
    let saving = 10_000i128 - i128::try_from(ratio_bps).ok()?;
    i32::try_from(saving).ok()
}

const fn splitmix64_next(state: u64) -> u64 {
    let mut z = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_attempt(task: &str, side: &str, model: &str, effort: &str) -> GovernanceAttempt {
        GovernanceAttempt {
            attempt: 1,
            task: task.to_string(),
            cohort: Cohort::Live,
            state: AttemptState::Reviewed,
            verdict: Some(Verdict::Pass),
            is_ref: false,
            series: Some("s1".to_string()),
            side: Some(side.to_string()),
            separate_workers: true,
            registrar: "coord".to_string(),
            worker: Some(format!("worker-{side}")),
            reviewer: Some("rev-indep".to_string()),
            released_workers: Vec::new(),
            claimed: true,
            submitted: true,
            objective: Some(format!("obj-{}", task.split('/').next().unwrap_or(task))),
            source_group: Some("g1".to_string()),
            input_digest: Some("a".repeat(64)),
            tags: vec!["holdout".to_string()],
            risk: "low".to_string(),
            family: "build".to_string(),
            complexity: 2,
            difficulty: 2,
            operation: Some("transform".to_string()),
            role: Some("standalone".to_string()),
            sources: Some("single".to_string()),
            profile: "provider-defaults".to_string(),
            model: model.to_string(),
            effort: effort.to_string(),
            method: Some("m".to_string()),
            reuse: None,
            acceptance: Some("acc".to_string()),
            context_key: Some("ctx".to_string()),
            started_epoch: Some(1_700_000_000),
            tokens: Some(10_000),
            fresh: Some(2_000),
            duration_ms: Some(1_000),
            review_seconds: Some(30),
            critical: Some(false),
            reopened: false,
            defect: None,
            pilot_version: Some(1),
        }
    }

    #[test]
    fn sample_plan_matches_python_constants() {
        let sp = sample_plan();
        assert_eq!(sp.minimum_pairs, 30);
        assert_eq!(sp.minimum_source_groups, 2);
        assert_eq!(sp.quality_margin_bps, 200);
        assert_eq!(sp.all_ties_quality_threshold, 247);
        // Python: quality_bounds(30, 0, 0)[0] == -0.14344141...
        assert!((-143_442..=-143_440).contains(&sp.all_ties_lower_micro));
    }

    #[test]
    fn quality_bounds_symmetry_and_validation() -> Result<(), CoreError> {
        assert!(quality_bounds(0, 0, 0).is_err());
        assert!(quality_bounds(10, 11, 0).is_err());
        let b1 = quality_bounds(30, 5, 1)?;
        let b2 = quality_bounds(30, 1, 5)?;
        assert_eq!(b1.lower_micro, -b2.upper_micro);
        assert_eq!(b1.upper_micro, -b2.lower_micro);
        assert!(b1.lower_micro < b1.upper_micro);
        Ok(())
    }

    #[test]
    fn review_hold_enforces_isolation() {
        let mut a = sample_attempt("t1/baseline", "baseline", "m1", "high");
        let mut b = sample_attempt("t1/candidate", "candidate", "m2", "low");
        b.objective = a.objective.clone();
        assert_eq!(
            review_hold(&[a.clone(), b.clone()], "t1/baseline", None),
            Some("Identify the reviewing session")
        );
        assert_eq!(
            review_hold(&[a.clone(), b.clone()], "t1/baseline", Some("coord")),
            Some("An independent session must review both sides")
        );
        assert_eq!(
            review_hold(
                &[a.clone(), b.clone()],
                "t1/baseline",
                Some("worker-candidate")
            ),
            Some("An independent session must review both sides")
        );
        a.released_workers.push("old-w".to_string());
        assert_eq!(
            review_hold(&[a.clone(), b.clone()], "t1/baseline", Some("old-w")),
            Some("An independent session must review both sides")
        );
        b.submitted = false;
        assert_eq!(
            review_hold(&[a.clone(), b.clone()], "t1/baseline", Some("independent")),
            Some("Both workers must submit before blind review")
        );
        b.submitted = true;
        assert_eq!(
            review_hold(&[a.clone(), b.clone()], "t1/baseline", Some("independent")),
            None
        );
        a.separate_workers = false;
        assert_eq!(review_hold(&[a, b], "t1/baseline", None), None);
    }

    #[test]
    fn pilot_budget_reserve_enforces_invariants() -> Result<(), CoreError> {
        let b = PilotBudget {
            allowance: 100_000,
            spent: 40_000,
            reserved: 10_000,
        };
        assert!(pilot_budget_reserve(b, 20_000, 1, Some(50)).is_err());
        assert!(pilot_budget_reserve(b, 20_000, 0, Some(5)).is_err());
        assert!(pilot_budget_reserve(b, 20_000, 0, None).is_err());
        assert!(pilot_budget_reserve(b, 50_001, 0, Some(50)).is_err());
        assert!(pilot_budget_reserve(b, u64::MAX, 0, Some(50)).is_err());
        let next = pilot_budget_reserve(b, 50_000, 0, Some(6))?;
        assert_eq!(next.reserved, 60_000);
        assert!(next.spent + next.reserved <= next.allowance);
        Ok(())
    }

    #[test]
    fn pilot_check_decision_stops_on_triggers() {
        let policy = PilotPolicy {
            version: 1,
            active: true,
            reason: None,
            algorithm: POLICY.to_string(),
            runtime: "rt1".to_string(),
            through: 10,
            expires_epoch: 2_000_000_000,
            allowance: 50_000,
            peak: 20_000,
        };
        let mut row = sample_attempt("p1", "baseline", "m1", "low");
        row.tokens = Some(15_000);
        assert_eq!(
            pilot_check_decision(&policy, &[row.clone()], false, 1_700_000_000, POLICY, "rt1"),
            PilotCheckDecision::Active {
                spent: 15_000,
                remaining: 35_000,
                outstanding: 0,
            }
        );
        assert_eq!(
            pilot_check_decision(&policy, &[row.clone()], true, 1_700_000_000, POLICY, "rt1"),
            PilotCheckDecision::Stop {
                reason: "supporting evidence changed".to_string(),
            }
        );
        row.defect = Some("unsafe-sharing:foo".to_string());
        assert_eq!(
            pilot_check_decision(&policy, &[row], false, 1_700_000_000, POLICY, "rt1"),
            PilotCheckDecision::Stop {
                reason: "critical outcome".to_string(),
            }
        );
    }

    #[test]
    fn valid_digest_strict_lowercase_sha256() {
        assert!(valid_digest(&"a".repeat(64)));
        assert!(!valid_digest(&"A".repeat(64)));
        assert!(!valid_digest(&"a".repeat(63)));
    }
}
