//! Pure zero-I/O paired experiment governance, promotion gate, and pilot budget checks.
//!
//! All numeric calculations use exact checked integer arithmetic (`u64`, `u128`, `i128`)
//! with zero floating-point operations.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::longhorizen_core::canonical_json::digest_value;
use crate::longhorizen_core::error::CoreError;
use crate::longhorizen_core::ledger::Attempt;
use crate::longhorizen_core::types::{AttemptState, Cohort, MAX_AGE_SECS, POLICY, Sha256Hex, Verdict};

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
/// Minimum capacity percentage exclusive threshold (`capacity > 5`).
pub const MIN_CAPACITY_EXCLUSIVE: u8 = 5;

const PAIRED_Z_NUM: u128 = 22_414;
const PAIRED_Z_HALF: u128 = 11_207;
const PAIRED_Z_DEN2: u128 = 100_000_000;
const PAIRED_Z2_NUM: u128 = 502_387_396;
const PAIRED_Z2_HALF: u128 = 251_193_698;
const PAIRED_Z2_QUARTER: u128 = 125_596_849;
const BOOTSTRAP_RESAMPLES: usize = 1_000;
const MAX_QUALITY_N: u64 = 1_000_000_000;
const _: () = {
    assert!(PAIRED_Z_HALF * 2 == PAIRED_Z_NUM && PAIRED_Z_NUM * PAIRED_Z_NUM == PAIRED_Z2_NUM);
    assert!(PAIRED_Z2_HALF * 2 == PAIRED_Z2_NUM && PAIRED_Z_HALF * PAIRED_Z_HALF == PAIRED_Z2_QUARTER && MIN_PAIRS == 30);
};

/// Returns the `(model, effort)` setting tuple for an [`Attempt`].
pub fn setting(attempt: &Attempt) -> (&str, &str) { (attempt.model.as_str(), attempt.effort.as_str()) }

/// Returns `true` if any retry in `history` changed `model`, `effort`, or `profile`.
pub fn changed_retry(history: &[Attempt]) -> bool {
    history.first().is_some_and(|f| history[1..].iter().any(|a| a.model != f.model || a.effort != f.effort || a.profile != f.profile))
}

/// Returns `true` if `value` is a strictly 64-character lowercase SHA-256 hex digest.
pub fn valid_digest(value: &str) -> bool { Sha256Hex::parse_hex(value).is_ok() }

/// Full governance metadata for a single attempt record matching `governance.py`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GovernanceAttempt {
    #[doc = "Attempt sequence identifier."] pub attempt: i64,
    #[doc = "Task key."] pub task: String,
    #[doc = "Cohort label (e.g., `\"live\"`)."] pub cohort: Cohort,
    #[doc = "Attempt lifecycle state."] pub state: AttemptState,
    #[doc = "Optional review verdict."] pub verdict: Option<Verdict>,
    #[doc = "True if this row represents a secondary ref/follow-up rather than primary assignment."] pub is_ref: bool,
    #[doc = "Optional paired series name."] pub series: Option<String>,
    #[doc = "Optional side (`\"baseline\"` or `\"candidate\"`)."] pub side: Option<String>,
    #[doc = "Whether separate worker sessions are required."] pub separate_workers: bool,
    #[doc = "Coordinator/registrar actor identity."] pub registrar: String,
    #[doc = "Assigned worker identity, if claimed."] pub worker: Option<String>,
    #[doc = "Reviewer identity, if reviewed."] pub reviewer: Option<String>,
    #[doc = "Workers who previously claimed and released this assignment."] pub released_workers: Vec<String>,
    #[doc = "Whether the assignment has been claimed."] pub claimed: bool,
    #[doc = "Whether a submission exists."] pub submitted: bool,
    #[doc = "Optional parent objective identifier."] pub objective: Option<String>,
    #[doc = "Optional source group identifier."] pub source_group: Option<String>,
    #[doc = "Optional lowercase SHA-256 input digest."] pub input_digest: Option<String>,
    #[doc = "Tags on this task."] pub tags: Vec<String>,
    #[doc = "Risk label (`\"low\"`, `\"high\"`, `\"unknown\"`)."] pub risk: String,
    #[doc = "Scope classification family."] pub family: String,
    #[doc = "Complexity score (`1..=5`)."] pub complexity: u8,
    #[doc = "Difficulty score (`1..=5`)."] pub difficulty: u8,
    #[doc = "Operation label."] pub operation: Option<String>,
    #[doc = "Role label."] pub role: Option<String>,
    #[doc = "Sources label."] pub sources: Option<String>,
    #[doc = "Profile label."] pub profile: String,
    #[doc = "Model identifier."] pub model: String,
    #[doc = "Effort identifier."] pub effort: String,
    #[doc = "Optional method label."] pub method: Option<String>,
    #[doc = "Optional reused procedure reference."] pub reuse: Option<String>,
    #[doc = "Optional acceptance criteria text."] pub acceptance: Option<String>,
    #[doc = "Canonicalized extra context key."] pub context_key: Option<String>,
    #[doc = "Start timestamp in Unix epoch seconds."] pub started_epoch: Option<i64>,
    #[doc = "Total tokens measured on this attempt."] pub tokens: Option<u64>,
    #[doc = "Uncached fresh tokens measured on this attempt."] pub fresh: Option<u64>,
    #[doc = "Duration measured on this attempt in milliseconds."] pub duration_ms: Option<u64>,
    #[doc = "Review effort in seconds."] pub review_seconds: Option<u64>,
    #[doc = "Explicit independent critical assessment (`None` = unassessed)."] pub critical: Option<bool>,
    #[doc = "Whether the task was reopened."] pub reopened: bool,
    #[doc = "Optional defect label (e.g., `\"unsafe-sharing:...\"`)."] pub defect: Option<String>,
    #[doc = "Optional pilot policy version that authorized this attempt."] pub pilot_version: Option<u64>,
}

impl GovernanceAttempt {
    /// Returns `true` if this attempt passed without critical or reopened flags.
    pub const fn is_accepted(&self) -> bool {
        matches!(self.verdict, Some(Verdict::Pass)) && !matches!(self.critical, Some(true)) && !self.reopened
    }
    /// Returns `true` if any tag equals `"holdout"`.
    pub fn is_holdout(&self) -> bool { self.tags.iter().any(|t| t == "holdout") }
}

/// Checks whether a paired history exhibits drift in `model`, `effort`, `profile`, `method`, or `reuse`.
pub fn changed_retry_meta(history: &[GovernanceAttempt]) -> bool {
    history.first().is_some_and(|f| {
        history[1..].iter().any(|a| a.model != f.model || a.effort != f.effort || a.profile != f.profile || a.method != f.method || a.reuse != f.reuse)
    })
}

/// Borrowed view of an attempt for blind-review isolation checks (usable by external stores).
#[derive(Debug, Clone, Copy)]
pub struct ReviewAttemptRef<'a> {
    #[doc = "Task key."] pub task: &'a str,
    #[doc = "Optional paired series name."] pub series: Option<&'a str>,
    #[doc = "Optional parent objective identifier."] pub objective: Option<&'a str>,
    #[doc = "True if this row represents a secondary ref/follow-up."] pub is_ref: bool,
    #[doc = "Whether separate worker sessions are required."] pub separate_workers: bool,
    #[doc = "Coordinator/registrar actor identity, when present."] pub registrar: Option<&'a str>,
    #[doc = "Assigned worker identity, if claimed."] pub worker: Option<&'a str>,
    #[doc = "Workers who previously claimed and released this assignment."] pub released_workers: &'a [String],
    #[doc = "Whether a submission exists."] pub submitted: bool,
}

/// Evaluates blind-review isolation over borrowed [`ReviewAttemptRef`] entries.
pub fn review_hold_raw(attempts: &[ReviewAttemptRef<'_>], target_task: &str, actor: Option<&str>) -> Option<&'static str> {
    check_review_hold(attempts, target_task, actor, |a| *a)
}

/// Evaluates whether blind review of `target_task` must be held for separate-worker isolation.
pub fn review_hold(attempts: &[GovernanceAttempt], target_task: &str, actor: Option<&str>) -> Option<&'static str> {
    check_review_hold(attempts, target_task, actor, |a| ReviewAttemptRef {
        task: &a.task, series: a.series.as_deref(), objective: a.objective.as_deref(),
        is_ref: a.is_ref, separate_workers: a.separate_workers, registrar: Some(&a.registrar),
        worker: a.worker.as_deref(), released_workers: &a.released_workers, submitted: a.submitted,
    })
}

fn check_review_hold<'a, T>(attempts: &'a [T], target_task: &str, actor: Option<&str>, view: impl Fn(&'a T) -> ReviewAttemptRef<'a>) -> Option<&'static str> {
    let Some(first) = attempts.iter().map(&view).find(|a| a.task == target_task) else { return Some("Target task not found"); };
    if !first.separate_workers { return None; }
    let Some(actor_id) = actor.filter(|s| !s.trim().is_empty()) else { return Some("Identify the reviewing session"); };
    let (mut count, mut all_submitted) = (0usize, true);
    for a in attempts.iter().map(&view).filter(|a| a.series == first.series && a.objective == first.objective && !a.is_ref) {
        if a.registrar == Some(actor_id) || a.worker == Some(actor_id) || a.released_workers.iter().any(|w| w == actor_id) {
            return Some("An independent session must review both sides");
        }
        count = count.saturating_add(1);
        all_submitted &= a.submitted;
    }
    (count != 2 || !all_submitted).then_some("Both workers must submit before blind review")
}

/// Confidence interval bounds on paired quality difference, expressed in micro-units (`10^-6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityBounds {
    #[doc = "Lower bound in micro-units (`-20_000` corresponds to `-0.02`)."] pub lower_micro: i64,
    #[doc = "Upper bound in micro-units."] pub upper_micro: i64,
}

/// Exact integer paired Wilson difference bounds matching `governance.py:quality_bounds`.
pub fn quality_bounds(n: u64, wins: u64, losses: u64) -> Result<QualityBounds, CoreError> {
    if n == 0 || n > MAX_QUALITY_N || wins > n || losses > n {
        return Err(CoreError::invalid_field("quality_bounds", "expected 1 <= n <= 1_000_000_000 and wins, losses <= n"));
    }
    let (lo_w, hi_l) = (wilson_bound_scaled(n, wins, false, 1_000_000)?, wilson_bound_scaled(n, losses, true, 1_000_000)?);
    let (hi_w, lo_l) = (wilson_bound_scaled(n, wins, true, 1_000_000)?, wilson_bound_scaled(n, losses, false, 1_000_000)?);
    Ok(QualityBounds {
        lower_micro: lo_w.checked_sub(hi_l).ok_or(CoreError::Overflow("quality_bounds::lower"))?,
        upper_micro: hi_w.checked_sub(lo_l).ok_or(CoreError::Overflow("quality_bounds::upper"))?,
    })
}

/// Exact integer paired Wilson difference bounds in basis points (`[-10_000, 10_000]`).
pub fn quality_bounds_bps(n: u64, wins: u64, losses: u64) -> [i64; 2] {
    if n == 0 { return [0, 0]; }
    let (w, l) = (wins.min(n), losses.min(n));
    let (Ok(lo_w), Ok(hi_l), Ok(hi_w), Ok(lo_l)) = (
        wilson_bound_scaled(n, w, false, 10_000), wilson_bound_scaled(n, l, true, 10_000),
        wilson_bound_scaled(n, w, true, 10_000), wilson_bound_scaled(n, l, false, 10_000),
    ) else { return [0, 0]; };
    [lo_w.saturating_sub(hi_l), hi_w.saturating_sub(lo_l)]
}

/// Integer square root (`floor(sqrt(n))`) using exact Newton iteration (zero floats).
pub const fn isqrt_u128(n: u128) -> u128 {
    if n < 2 { return n; }
    let mut x = 1u128 << (128u32.saturating_sub(n.leading_zeros())).div_ceil(2);
    loop {
        let next = (x + n / x) >> 1;
        if next >= x { return x; }
        x = next;
    }
}

/// Sample-size plan matching `governance.py:sample_plan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SamplePlan {
    #[doc = "Minimum required complete pairs (`30`)."] pub minimum_pairs: u64,
    #[doc = "Minimum required independent source groups (`2`)."] pub minimum_source_groups: u64,
    #[doc = "Non-inferiority quality margin in basis points (`200` = `0.02`)."] pub quality_margin_bps: u32,
    #[doc = "Lower bound at `(MIN_PAIRS, 0, 0)` in micro-units (`10^-6`)."] pub all_ties_lower_micro: i64,
    #[doc = "Pair count threshold for all-ties non-inferiority (`247`)."] pub all_ties_quality_threshold: u64,
}

/// Returns the static sample plan constants derived with exact integer math.
pub fn sample_plan() -> SamplePlan {
    SamplePlan {
        minimum_pairs: MIN_PAIRS, minimum_source_groups: MIN_SOURCE_GROUPS, quality_margin_bps: QUALITY_MARGIN_BPS,
        all_ties_lower_micro: quality_bounds(MIN_PAIRS, 0, 0).map_or(-1_000_000, |b| b.lower_micro),
        all_ties_quality_threshold: u64::try_from((PAIRED_Z2_NUM * 49) / PAIRED_Z_DEN2 + 1).unwrap_or(247),
    }
}

/// One objective pair entry in a [`CompareSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparePairSpec {
    #[doc = "Source group identifier."] pub group: String,
    #[doc = "Baseline task name."] pub baseline: String,
    #[doc = "Candidate task name."] pub candidate: String,
    #[doc = "Explicit pair-level critical flag (`Some(false)` required for eligibility)."] pub critical: Option<bool>,
}

/// Paired comparison specification passed to [`compare_gate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareSpec {
    #[doc = "Optional registered series name."] pub series: Option<String>,
    #[doc = "Non-empty list of objective pairs."] pub pairs: Vec<ComparePairSpec>,
}

/// Result of [`compare_gate`], using exact integer units throughout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareGateResult {
    #[doc = "Active routing policy identifier."] pub policy: String,
    #[doc = "Latest ledger sequence included."] pub through: i64,
    #[doc = "Total registered pairs in `spec`."] pub registered_pairs: u64,
    #[doc = "Complete reviewed pairs included in statistics."] pub complete_pairs: u64,
    #[doc = "Unfinished or environment-blocked pairs."] pub unfinished_pairs: u64,
    #[doc = "Pairs with two separately claimed sessions and independent review."] pub separately_claimed_pairs: u64,
    #[doc = "Pairs with changed settings/method/profile/reuse on retry."] pub changed_retry_pairs: u64,
    #[doc = "Pairs missing explicit critical assessment."] pub missing_assessment: u64,
    #[doc = "Additional complete pairs needed to reach [`MIN_PAIRS`]."] pub minimum_more_pairs: u64,
    #[doc = "Static sample-plan reference values."] pub sample_plan: SamplePlan,
    #[doc = "Runtime digest string recorded with the gate evaluation."] pub runtime: String,
    #[doc = "Earliest evidence expiration epoch seconds (`min_started + MAX_AGE_SECS`)."] pub evidence_expires_epoch: Option<i64>,
    #[doc = "Count of distinct source groups across pairs."] pub source_groups: u64,
    #[doc = "True iff zero hold reasons apply."] pub eligible_for_review: bool,
    #[doc = "Sorted hold reasons blocking promotion review."] pub holds: Vec<String>,
    #[doc = "Deterministic SHA-256 manifest digest."] pub manifest: String,
    #[doc = "Total fresh tokens `[baseline, candidate]`, when complete."] pub fresh_input: Option<[u64; 2]>,
    #[doc = "Total review seconds `[baseline, candidate]`, when complete."] pub review_seconds: Option<[u64; 2]>,
    #[doc = "Baseline `(model, effort)`, when uniform."] pub baseline: Option<(String, String)>,
    #[doc = "Candidate `(model, effort)`, when uniform."] pub candidate: Option<(String, String)>,
    #[doc = "Mean paired quality change in micro-units."] pub quality_change_micro: Option<i64>,
    #[doc = "Paired Wilson quality difference interval in micro-units."] pub estimated_quality_interval: Option<QualityBounds>,
    #[doc = "Rescue count (baseline failed, candidate passed)."] pub rescues: Option<u64>,
    #[doc = "Regression count (baseline passed, candidate failed)."] pub regressions: Option<u64>,
    #[doc = "Tie count."] pub ties: Option<u64>,
    #[doc = "Maximum single-task total tokens across observed pairs."] pub peak_tokens: Option<u64>,
    #[doc = "Accepted counts `[baseline, candidate]`."] pub accepted: Option<[u64; 2]>,
    #[doc = "Measured cost saving in basis points (`1_000` = `10%`)."] pub saving_bps: Option<i32>,
    #[doc = "Bootstrap 95% interval for cost saving in basis points (when `n >= MIN_PAIRS`)."] pub estimated_saving_interval_bps: Option<(i32, i32)>,
    #[doc = "Upper-tail p95 duration in milliseconds `[baseline, candidate]`."] pub p95_duration_ms: Option<[u64; 2]>,
}

type PairObs = (bool, u64, u64, bool, u64, u64);

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ScopeKey<'a> {
    family: &'a str, complexity: u8, difficulty: u8,
    operation: Option<&'a str>, role: Option<&'a str>, sources: Option<&'a str>, profile: &'a str,
    base_model: &'a str, base_effort: &'a str, cand_model: &'a str, cand_effort: &'a str,
}

fn take_pair_side<'h, 's>(groups: &BTreeMap<&'h str, &'h [GovernanceAttempt]>, seen: &mut BTreeSet<&'s str>, field: &'static str, name: &'s str) -> Result<&'h [GovernanceAttempt], CoreError> {
    groups.get(name).copied().filter(|_| seen.insert(name))
        .ok_or_else(|| CoreError::invalid_field(field, "pair needs two unique recorded live tasks"))
}

/// Evaluates paired promotion-gate eligibility matching `governance.py:compare_gate`.
pub fn compare_gate(
    histories: &[Vec<GovernanceAttempt>],
    spec: &CompareSpec,
    now_secs: i64,
    runtime_digest: &str,
    through_seq: i64,
) -> Result<CompareGateResult, CoreError> {
    if spec.pairs.is_empty() { return Err(CoreError::invalid_field("pairs", "expected a nonempty list of objective pairs")); }
    let groups: BTreeMap<&str, &[GovernanceAttempt]> = histories.iter()
        .filter_map(|h| h.first().filter(|f| f.cohort == Cohort::Live).map(|f| (f.task.as_str(), h.as_slice())))
        .collect();
    let (mut seen, mut inputs, mut sources, mut digests) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let (mut settings, mut conds, mut reasons): (BTreeSet<ScopeKey<'_>>, BTreeSet<Option<&str>>, BTreeSet<&'static str>) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let (mut obs, mut fresh_pairs, mut review_pairs, mut starts) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut missing_ass, mut unfinished, mut handoffs, mut changed) = (0u64, 0u64, 0u64, 0u64);

    for pair in &spec.pairs {
        if pair.group.trim().is_empty() { return Err(CoreError::invalid_field("pair.group", "each pair needs a source group")); }
        sources.insert(pair.group.as_str());
        let base_h = take_pair_side(&groups, &mut seen, "pair.baseline", &pair.baseline)?;
        let cand_h = take_pair_side(&groups, &mut seen, "pair.candidate", &pair.candidate)?;
        let (Some(left), Some(right)) = (base_h.first(), cand_h.first()) else {
            return Err(CoreError::InvalidState("empty task history in pair".to_string()));
        };
        if left.separate_workers || right.separate_workers {
            if valid_separate_pair(base_h, cand_h, left, right) { handoffs = handoffs.saturating_add(1); }
            else { reasons.insert("require two claimed sessions and independent review"); }
        }
        let Some(obj) = left.objective.as_deref().filter(|s| !s.is_empty()) else {
            return Err(CoreError::invalid_field("objective", "pair must declare objective"));
        };
        if right.objective.as_deref() != Some(obj) { return Err(CoreError::invalid_field("objective", "pair the same declared objective")); }
        if !inputs.insert(obj) { return Err(CoreError::invalid_field("objective", "an objective may contribute only once")); }
        if !same_contract(left, right) { return Err(CoreError::invalid_field("contract", "pairs must share classification, profile and acceptance criteria")); }
        conds.insert(left.context_key.as_deref());

        if base_h.iter().chain(cand_h).any(|a| a.critical.is_none()) {
            missing_ass = missing_ass.saturating_add(1);
            reasons.insert("explicit independent critical assessment required");
        }
        for (cond, msg) in [
            (left.series != spec.series || right.series != spec.series
                || (spec.series.is_some() && (left.side.as_deref() != Some("baseline") || right.side.as_deref() != Some("candidate"))),
                "use the registered series and original settings"),
            (!left.is_holdout() || !right.is_holdout() || left.risk != "low" || right.risk != "low", "require predeclared low-risk holdouts"),
            (pair.critical != Some(false) || base_h.iter().chain(cand_h).any(|a| matches!(a.critical, Some(true)) || a.reopened), "critical regression or missing assessment"),
            (pair.group == "unknown" || left.source_group.as_deref() != Some(pair.group.as_str()) || right.source_group.as_deref() != Some(pair.group.as_str()), "unverified source groups"),
            (!left.input_digest.as_deref().is_some_and(|d| valid_digest(d) && right.input_digest.as_deref() == Some(d) && !digests.contains(d)), "need distinct matched input digests"),
        ] {
            if cond { reasons.insert(msg); }
        }
        for side in [left, right] {
            if let Some(st) = side.started_epoch {
                starts.push(st);
                if !now_secs.checked_sub(st).is_some_and(|a| (0..MAX_AGE_SECS).contains(&a)) { reasons.insert("stale or future comparison"); }
            } else { reasons.insert("stale or future comparison"); }
        }
        if let Some(d) = left.input_digest.as_deref() { digests.insert(d); }

        let drift = changed_retry_meta(base_h) || changed_retry_meta(cand_h);
        if drift { changed = changed.saturating_add(1); reasons.insert("retry changed a registered setting, method or procedure"); }
        let ((fb, fc), (rb, rc)) = (sum_pair_field(base_h, cand_h, |a| a.fresh)?, sum_pair_field(base_h, cand_h, |a| a.review_seconds)?);
        match (fb, fc, rb, rc) {
            (Some(fb), Some(fc), Some(rb), Some(rc)) if !drift => { fresh_pairs.push([fb, fc]); review_pairs.push([rb, rc]); }
            (Some(_), Some(_), Some(_), Some(_)) => {}
            _ => { reasons.insert("incomplete fresh input or review effort"); }
        }
        settings.insert(ScopeKey {
            family: &left.family, complexity: left.complexity, difficulty: left.difficulty,
            operation: left.operation.as_deref(), role: left.role.as_deref(), sources: left.sources.as_deref(), profile: &left.profile,
            base_model: &left.model, base_effort: &left.effort, cand_model: &right.model, cand_effort: &right.effort,
        });

        let ((tb, tc), (db, dc)) = (sum_pair_field(base_h, cand_h, |a| a.tokens)?, sum_pair_field(base_h, cand_h, |a| a.duration_ms)?);
        let all_reviewed = base_h.iter().chain(cand_h).all(|a| a.state == AttemptState::Reviewed);
        let env_blocked = [base_h, cand_h].into_iter().any(|h| h.last().is_some_and(|a| a.verdict == Some(Verdict::Environment)));
        if !all_reviewed || tb.is_none() || tc.is_none() || db.is_none() || dc.is_none() {
            reasons.insert("incomplete usage or reviews");
            unfinished = unfinished.saturating_add(1);
        } else if env_blocked {
            reasons.insert("unresolved environment");
            unfinished = unfinished.saturating_add(1);
        } else if !drift {
            if let (Some(tb), Some(tc), Some(db), Some(dc)) = (tb, tc, db, dc) {
                obs.push((base_h.last().is_some_and(GovernanceAttempt::is_accepted), tb, db, cand_h.last().is_some_and(GovernanceAttempt::is_accepted), tc, dc));
            }
        }
    }

    for (&task, &h) in &groups {
        if seen.contains(task) { continue; }
        let Some(row) = h.first() else { continue; };
        let ov = row.objective.as_deref().is_some_and(|o| inputs.contains(o)) || row.input_digest.as_deref().is_some_and(|d| digests.contains(d));
        if !row.is_holdout() {
            if ov || row.source_group.as_deref().is_some_and(|g| sources.contains(g)) {
                reasons.insert("training overlaps held-out sources, inputs or objectives");
            }
        } else if ov || (spec.series.is_some() && row.series == spec.series)
            || (row.series.is_none() && settings.iter().any(|s| scope_matches_holdout(s, row)))
        {
            reasons.insert("omitted holdouts in the compared scope");
        }
    }

    let (obs_len, src_len) = (to_u64(obs.len()), to_u64(sources.len()));
    if settings.len() != 1 { reasons.insert("mixed classes or worker pairs"); }
    if conds.len() != 1 { reasons.insert("mixed methods, contracts or tool environments"); }
    if src_len < MIN_SOURCE_GROUPS || obs_len < MIN_PAIRS { reasons.insert("need 30 complete paired objectives across two source groups"); }
    let fresh_input = sum_pair_metric(&fresh_pairs, "fresh_input regression", &mut reasons);
    let review_seconds = sum_pair_metric(&review_pairs, "review_seconds regression", &mut reasons);
    let (baseline, candidate) = if let Some(s) = settings.first().filter(|_| settings.len() == 1) {
        if s.base_model == s.cand_model && s.base_effort == s.cand_effort { reasons.insert("no distinct routing change"); }
        (Some((s.base_model.to_owned(), s.base_effort.to_owned())), Some((s.cand_model.to_owned(), s.cand_effort.to_owned())))
    } else { (None, None) };

    let stats = summarize_observations(&obs, &mut reasons)?;
    let evidence_expires_epoch = starts.iter().min().and_then(|&m| m.checked_add(MAX_AGE_SECS));
    let manifest_payload = json!([
        POLICY, runtime_digest, through_seq, spec.series,
        spec.pairs.iter().map(|p| json!({ "group": p.group, "baseline": p.baseline, "candidate": p.candidate, "critical": p.critical })).collect::<Vec<Value>>(),
    ]);
    let manifest = digest_value(&manifest_payload)?.to_hex();
    let holds: Vec<String> = reasons.into_iter().map(str::to_owned).collect();

    Ok(CompareGateResult {
        policy: POLICY.to_string(), through: through_seq, registered_pairs: to_u64(spec.pairs.len()),
        complete_pairs: obs_len, unfinished_pairs: unfinished, separately_claimed_pairs: handoffs,
        changed_retry_pairs: changed, missing_assessment: missing_ass,
        minimum_more_pairs: MIN_PAIRS.saturating_sub(obs_len), sample_plan: sample_plan(),
        runtime: runtime_digest.to_string(), evidence_expires_epoch, source_groups: src_len,
        eligible_for_review: holds.is_empty(), holds, manifest, fresh_input, review_seconds,
        baseline, candidate, quality_change_micro: stats.0, estimated_quality_interval: stats.1,
        rescues: stats.2, regressions: stats.3, ties: stats.4, peak_tokens: stats.5,
        accepted: stats.6, saving_bps: stats.7, estimated_saving_interval_bps: stats.8, p95_duration_ms: stats.9,
    })
}

/// Active or inactive pilot policy record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PilotPolicy {
    #[doc = "Policy version sequence number."] pub version: u64,
    #[doc = "Whether the pilot is currently active."] pub active: bool,
    #[doc = "Inactive reason, if not active."] pub reason: Option<String>,
    #[doc = "Algorithm identifier (e.g., `\"shadow-3\"`)."] pub algorithm: String,
    #[doc = "Runtime digest frozen at activation."] pub runtime: String,
    #[doc = "Sequence cutoff frozen at activation."] pub through: i64,
    #[doc = "Expiration timestamp in Unix epoch seconds."] pub expires_epoch: i64,
    #[doc = "Maximum allowed token spend across the pilot."] pub allowance: u64,
    #[doc = "Observed peak tokens required to reserve one task."] pub peak: u64,
}

/// Outcome of checking whether an active pilot may continue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PilotCheckDecision {
    /// Pilot remains active with exact remaining allowance.
    Active {
        #[doc = "Tokens spent across pilot tasks so far."] spent: u64,
        #[doc = "Remaining token allowance (`allowance - spent`)."] remaining: u64,
        #[doc = "Count of pilot attempts not yet in `Reviewed` state."] outstanding: u64,
    },
    /// Pilot must be stopped immediately with this reason.
    Stop { #[doc = "Rollback trigger reason."] reason: String },
    /// Pilot is already inactive.
    Inactive { #[doc = "Inactive reason."] reason: String },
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
        return PilotCheckDecision::Inactive { reason: policy.reason.clone().unwrap_or_else(|| "default routing".to_string()) };
    }
    let (mut spent, mut outstanding, mut overflowed, mut crit, mut bad_tel, mut bad_rev) = (0u64, 0u64, false, false, false, false);
    for a in pilot_rows {
        if let Some(t) = a.tokens { match spent.checked_add(t) { Some(sum) => spent = sum, None => overflowed = true } }
        if a.state != AttemptState::Reviewed { outstanding = outstanding.saturating_add(1); }
        let prefix = a.defect.as_deref().and_then(|d| d.split(':').next()).unwrap_or("");
        crit |= matches!(a.critical, Some(true)) || a.reopened || matches!(prefix, "unsafe-sharing" | "duplicate-dispatch");
        bad_tel |= a.state != AttemptState::Working && (a.tokens.is_none_or(|t| t == 0) || a.duration_ms.is_none_or(|d| d == 0) || a.fresh.is_none());
        bad_rev |= a.state == AttemptState::Reviewed && (a.critical.is_none() || a.review_seconds.is_none());
    }
    let stop_reason = [
        (now_secs >= policy.expires_epoch, "expired"),
        (policy.algorithm != active_algorithm || policy.runtime != active_runtime, "policy version changed"),
        (evidence_changed_after_through, "supporting evidence changed"),
        (crit, "critical outcome"),
        (bad_tel, "incomplete pilot telemetry"),
        (bad_rev, "incomplete independent pilot review"),
        (overflowed || spent > policy.allowance, "pilot allowance exceeded"),
    ].into_iter().find_map(|(c, m)| c.then_some(m));
    match stop_reason {
        Some(reason) => PilotCheckDecision::Stop { reason: reason.to_string() },
        None => PilotCheckDecision::Active { spent, remaining: policy.allowance.saturating_sub(spent), outstanding },
    }
}

/// Checked token budget enforcing `spent + reserved <= allowance`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PilotBudget {
    #[doc = "Total approved allowance."] pub allowance: u64,
    #[doc = "Settled tokens already spent."] pub spent: u64,
    #[doc = "Tokens currently reserved for active work."] pub reserved: u64,
}

/// Reserves `cost` tokens while preserving `spent + reserved <= allowance`.
pub fn pilot_budget_reserve(budget: PilotBudget, cost: u64, outstanding: u64, capacity_pct: Option<u8>) -> Result<PilotBudget, CoreError> {
    const BUDGET_MSG: &str = "Resolve the previous pilot review or revisit the remaining budget";
    if outstanding != 0 { return Err(CoreError::InvalidState(BUDGET_MSG.to_string())); }
    if !capacity_pct.is_some_and(|p| p > MIN_CAPACITY_EXCLUSIVE) {
        return Err(CoreError::InvalidState("Refresh capacity or wait for more allowance".to_string()));
    }
    if budget.spent.checked_add(budget.reserved).ok_or(CoreError::Overflow("pilot_budget_reserve::committed"))? > budget.allowance {
        return Err(CoreError::InvalidState("Pilot budget invariant violated: spent + reserved > allowance".to_string()));
    }
    let reserved = budget.reserved.checked_add(cost).ok_or(CoreError::Overflow("pilot_budget_reserve::reserved"))?;
    if budget.spent.checked_add(reserved).ok_or(CoreError::Overflow("pilot_budget_reserve::total"))? > budget.allowance {
        return Err(CoreError::InvalidState(BUDGET_MSG.to_string()));
    }
    Ok(PilotBudget { allowance: budget.allowance, spent: budget.spent, reserved })
}

type ObsTuple = (Option<i64>, Option<QualityBounds>, Option<u64>, Option<u64>, Option<u64>, Option<u64>, Option<[u64; 2]>, Option<i32>, Option<(i32, i32)>, Option<[u64; 2]>);

fn summarize_observations(obs: &[PairObs], reasons: &mut BTreeSet<&'static str>) -> Result<ObsTuple, CoreError> {
    if obs.is_empty() { return Ok((None, None, None, None, None, None, None, None, None, None)); }
    let obs_len = to_u64(obs.len());
    let (mut wins, mut losses, mut base_acc, mut cand_acc, mut peak, mut c0, mut c1) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u128, 0u128);
    for &(ab, tb, _, ac, tc, _) in obs {
        if ac && !ab { wins = wins.saturating_add(1); } else if ab && !ac { losses = losses.saturating_add(1); }
        if ab { base_acc = base_acc.saturating_add(1); }
        if ac { cand_acc = cand_acc.saturating_add(1); }
        peak = peak.max(tb).max(tc);
        c0 = c0.saturating_add(u128::from(tb));
        c1 = c1.saturating_add(u128::from(tc));
    }
    let iv = quality_bounds(obs_len, wins, losses)?;
    let qc = i64::try_from(((i128::from(wins) - i128::from(losses)) * 1_000_000) / i128::from(obs_len))
        .map_err(|_| CoreError::Overflow("quality_change_micro"))?;
    if iv.lower_micro <= -QUALITY_MARGIN_MICRO { reasons.insert("quality advantage or noninferiority uncertain"); }

    let saving_bps = saving_from_totals_bps(u128::from(base_acc), u128::from(cand_acc), c0, c1);
    let mut saving_ci = None;
    if saving_bps.is_none_or(|g| g < MIN_SAVING_BPS) {
        reasons.insert("less than 10 percent measured saving or no passes");
    } else if obs_len >= MIN_PAIRS {
        match bootstrap_saving_ci(obs) {
            None => { reasons.insert("unstable cost denominator"); }
            Some((lo, hi)) => { saving_ci = Some((lo, hi)); if lo <= 0 { reasons.insert("cost improvement uncertain"); } }
        }
    }
    let p95_idx = obs.len().saturating_mul(95).div_ceil(100).saturating_sub(1);
    let (mut d0, mut d1): (Vec<u64>, Vec<u64>) = obs.iter().map(|r| (r.2, r.5)).unzip();
    d0.sort_unstable();
    d1.sort_unstable();
    let (t0, t1) = (d0.get(p95_idx).copied().unwrap_or(0), d1.get(p95_idx).copied().unwrap_or(0));
    if t1 > t0 { reasons.insert("slower upper tail"); }
    Ok((Some(qc), Some(iv), Some(wins), Some(losses), Some(obs_len.saturating_sub(wins).saturating_sub(losses)), Some(peak), Some([base_acc, cand_acc]), saving_bps, saving_ci, Some([t0, t1])))
}

fn bootstrap_saving_ci(obs: &[PairObs]) -> Option<(i32, i32)> {
    let n_u64 = u64::try_from(obs.len()).ok().filter(|&n| n > 0)?;
    let (mut state, mut samples) = (42u64, Vec::with_capacity(BOOTSTRAP_RESAMPLES));
    for _ in 0..BOOTSTRAP_RESAMPLES {
        let (mut x, mut y, mut c0, mut c1) = (0u128, 0u128, 0u128, 0u128);
        for _ in 0..obs.len() {
            state = splitmix64_next(state);
            if let Some(&(ab, tb, _, ac, tc, _)) = obs.get(usize::try_from(state % n_u64).unwrap_or(0)) {
                x = x.saturating_add(u128::from(ab));
                y = y.saturating_add(u128::from(ac));
                c0 = c0.saturating_add(u128::from(tb));
                c1 = c1.saturating_add(u128::from(tc));
            }
        }
        samples.push(saving_from_totals_bps(x, y, c0, c1)?);
    }
    samples.sort_unstable();
    Some((*samples.get(24)?, *samples.get(974)?))
}

fn valid_separate_pair(base_h: &[GovernanceAttempt], cand_h: &[GovernanceAttempt], left: &GovernanceAttempt, right: &GovernanceAttempt) -> bool {
    let (mut workers, mut blocked) = (BTreeSet::new(), BTreeSet::new());
    for side in [left, right] {
        if let Some(w) = side.worker.as_deref() { workers.insert(w); blocked.insert(w); }
        blocked.insert(side.registrar.as_str());
        blocked.extend(side.released_workers.iter().map(String::as_str));
    }
    workers.len() == 2 && left.claimed && right.claimed && left.separate_workers && right.separate_workers
        && !base_h.iter().chain(cand_h).any(|a| a.reviewer.as_deref().is_some_and(|r| blocked.contains(r)))
}

fn same_contract(a: &GovernanceAttempt, b: &GovernanceAttempt) -> bool {
    a.family == b.family && a.complexity == b.complexity && a.difficulty == b.difficulty && a.operation == b.operation
        && a.role == b.role && a.sources == b.sources && a.profile == b.profile && a.risk == b.risk
        && a.reuse == b.reuse && a.context_key == b.context_key && a.acceptance == b.acceptance
}

fn scope_matches_holdout(s: &ScopeKey<'_>, r: &GovernanceAttempt) -> bool {
    s.family == r.family && s.complexity == r.complexity && s.difficulty == r.difficulty
        && s.operation == r.operation.as_deref() && s.role == r.role.as_deref() && s.sources == r.sources.as_deref() && s.profile == r.profile
        && ((r.model == s.base_model && r.effort == s.base_effort) || (r.model == s.cand_model && r.effort == s.cand_effort))
}

fn sum_pair_field(base_h: &[GovernanceAttempt], cand_h: &[GovernanceAttempt], f: impl Fn(&GovernanceAttempt) -> Option<u64>) -> Result<(Option<u64>, Option<u64>), CoreError> {
    let sum = |h: &[GovernanceAttempt]| h.iter().try_fold(Some(0u64), |acc, a| match (acc, f(a)) {
        (Some(t), Some(v)) => t.checked_add(v).map(Some).ok_or(CoreError::Overflow("governance::sum_opt_u64")),
        _ => Ok(None),
    });
    Ok((sum(base_h)?, sum(cand_h)?))
}

fn sum_pair_metric(pairs: &[[u64; 2]], reg_hold: &'static str, reasons: &mut BTreeSet<&'static str>) -> Option<[u64; 2]> {
    if pairs.is_empty() { return None; }
    let (b, c) = pairs.iter().fold((0u64, 0u64), |(b, c), p| (b.saturating_add(p[0]), c.saturating_add(p[1])));
    if c > b { reasons.insert(reg_hold); }
    Some([b, c])
}

fn wilson_bound_scaled(n: u64, s: u64, upper: bool, scale: u128) -> Result<i64, CoreError> {
    let (n_u, s_u) = (u128::from(n), u128::from(s));
    let term1 = s_u.checked_mul(n_u.saturating_sub(s_u)).and_then(|v| v.checked_mul(PAIRED_Z_DEN2)).ok_or(CoreError::Overflow("wilson_bound::radicand"))? / n_u;
    let radicand = term1.checked_add(PAIRED_Z2_QUARTER).ok_or(CoreError::Overflow("wilson_bound::radicand_add"))?;
    let margin = PAIRED_Z_NUM.checked_mul(isqrt_u128(radicand)).ok_or(CoreError::Overflow("wilson_bound::margin"))?;
    let base = s_u.checked_mul(PAIRED_Z_DEN2).and_then(|v| v.checked_add(PAIRED_Z2_HALF)).ok_or(CoreError::Overflow("wilson_bound::base"))?;
    let num = if upper { base.checked_add(margin).ok_or(CoreError::Overflow("wilson_bound::num_hi"))? } else { base.saturating_sub(margin) };
    let den = n_u.checked_mul(PAIRED_Z_DEN2).and_then(|v| v.checked_add(PAIRED_Z2_NUM)).ok_or(CoreError::Overflow("wilson_bound::den"))?;
    i64::try_from(mul_div_round_u128(num, scale, den)?).map_err(|_| CoreError::Overflow("wilson_bound::i64"))
}

fn mul_div_round_u128(a: u128, b: u128, den: u128) -> Result<u128, CoreError> {
    if den == 0 { return Err(CoreError::Overflow("mul_div_round_u128::zero")); }
    if let Some(prod) = a.checked_mul(b) { return Ok(prod.saturating_add(den / 2) / den); }
    let q_part = (a / den).checked_mul(b).ok_or(CoreError::Overflow("mul_div_round_u128::q"))?;
    let r_part = (a % den).checked_mul(b).ok_or(CoreError::Overflow("mul_div_round_u128::r"))?;
    q_part.checked_add(r_part.saturating_add(den / 2) / den).ok_or(CoreError::Overflow("mul_div_round_u128::sum"))
}

fn saving_from_totals_bps(x: u128, y: u128, c0: u128, c1: u128) -> Option<i32> {
    if x == 0 || y == 0 || c0 == 0 { return None; }
    i32::try_from(10_000i128 - i128::try_from(mul_div_round_u128(c1.checked_mul(x)?, 10_000, c0.checked_mul(y)?).ok()?).ok()?).ok()
}

const fn splitmix64_next(state: u64) -> u64 {
    let mut z = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn to_u64(n: usize) -> u64 { u64::try_from(n).unwrap_or(u64::MAX) }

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
