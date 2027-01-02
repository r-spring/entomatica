//! Pure zero-I/O reporting, lookup, scorecard, prioritization, ranker comparison, and weekly reports.
//!
//! Mirrors the read-only reporting surface of `hub.py` (lines 250-450) and `analytics.py`
//! using exact integer and fixed-decimal arithmetic (zero floating-point operations).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize, Serializer};

use crate::longhorizen_core::analytics::{
    RecommendQuery, RecommendResult, RecoveryStats, build_task_to_unit, collect_histories, is_known,
    laplace_fixed3, recommend, recommend_with_units, recovery_costs, unit_rollup,
    whole_units_indexed, within_age,
};
use crate::longhorizen_core::error::CoreError;
use crate::longhorizen_core::governance::changed_retry;
use crate::longhorizen_core::grouping::{linked_units, separate, unfinished_siblings, whole_groups};
use crate::longhorizen_core::ledger::{Attempt, EventRecord, accepted, first_scored, is_holdout, pending_live, project_attempts};
use crate::longhorizen_core::types::{
    AttemptState, Cohort, EventSeq, FixedDecimal3, MAX_AGE_SECS, MIN_PASS_BPS, MIN_STARTS, POLICY,
    Risk, Stage, Verdict,
};
use crate::longhorizen_core::util::{div_round_u64, parse_scaled_decimal};

const WEEK_SECS: i64 = 7 * 86_400;
const MIN_NEIGHBOR_MASS_MILLI: u64 = 3_000;
const DEFAULT_PAIRED_BASE_TOKENS: u64 = 18_000;

fn serialize_opt_fixed3<S: Serializer>(v: &Option<FixedDecimal3>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(x) => s.serialize_str(&x.to_decimal_string()),
        None => s.serialize_none(),
    }
}

/// Exact integer distribution summary (median and p95 for `measured >= 20`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Distribution {
    #[doc = "Count of non-missing observations."] pub measured: u64,
    #[doc = "Total eligible records considered."] pub eligible: u64,
    #[doc = "Exact integer median (half-up rounded for even sample counts)."] pub median: Option<u64>,
    #[doc = "Upper-tail 95th percentile when `measured >= 20`."] pub p95: Option<u64>,
}

/// Computes an integer [`Distribution`] over optional `u64` observations.
pub fn distribution(values: &[Option<u64>]) -> Distribution {
    let mut obs: Vec<u64> = values.iter().filter_map(|v| *v).collect();
    obs.sort_unstable();
    let m = obs.len();
    let median = match m {
        0 => None,
        n if n % 2 == 1 => obs.get(n / 2).copied(),
        n => Some(div_round_u64(u128::from(obs[n / 2 - 1]).saturating_add(u128::from(obs[n / 2])), 2)),
    };
    let p95 = (m >= 20).then(|| obs.get(m.saturating_mul(95).div_ceil(100).saturating_sub(1)).copied()).flatten();
    Distribution { measured: to_u64(m), eligible: to_u64(values.len()), median, p95 }
}

/// Filter criteria for [`lookup`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupFilters {
    #[doc = "Optional operation label."] pub operation: Option<String>,
    #[doc = "Optional family label."] pub family: Option<String>,
    #[doc = "Optional complexity score (`1..=5`)."] pub complexity: Option<u8>,
    #[doc = "Optional difficulty score (`1..=5`)."] pub difficulty: Option<u8>,
    #[doc = "Optional attempt stage label."] pub stage: Option<String>,
    #[doc = "Optional cohort label."] pub cohort: Option<String>,
    #[doc = "Required tags (all must be present)."] pub tags: Vec<String>,
    #[doc = "Optional case-insensitive substring query."] pub query: Option<String>,
}

/// Aggregated summary row grouped by `(cohort, family, complexity, difficulty, stage, model, effort)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryRow {
    #[doc = "Cohort label."] pub cohort: String,
    #[doc = "Family label."] pub family: String,
    #[doc = "Complexity score."] pub complexity: u8,
    #[doc = "Difficulty score."] pub difficulty: u8,
    #[doc = "Stage label."] pub stage: String,
    #[doc = "Model identifier."] pub model: String,
    #[doc = "Effort identifier."] pub effort: String,
    #[doc = "Accepted pass count."] pub passed: u64,
    #[doc = "Scored attempt count (excludes `environment` and pending)."] pub scored: u64,
    #[doc = "Outcome/state histogram."] pub outcomes: BTreeMap<String, u64>,
    #[doc = "Count of token-measured attempts."] pub measured: u64,
    #[doc = "Total tokens across measured attempts, when any exist."] pub total_tokens: Option<u64>,
    #[doc = "Count of duration-measured attempts."] pub timed: u64,
    #[doc = "Total duration in milliseconds across timed attempts, when any exist."] pub total_ms: Option<u64>,
}

/// Output of [`lookup`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LookupResult {
    #[doc = "Latest ledger sequence included."] pub through: i64,
    #[doc = "Matching attempt count."] pub matches: u64,
    #[doc = "Evidence status (`\"observations only\"` or `\"unknown\"`)."] pub evidence: &'static str,
    #[doc = "Grouped summary rows."] pub summary: Vec<SummaryRow>,
    #[doc = "Matching projected attempts."] pub attempts: Vec<Attempt>,
}

/// Groups projected attempts matching `hub.py:summarize`.
pub fn summarize(attempts: &[Attempt]) -> Vec<SummaryRow> {
    type Key<'a> = (&'a str, &'a str, u8, u8, &'a str, &'a str, &'a str);
    let mut groups: BTreeMap<Key<'_>, Vec<&Attempt>> = BTreeMap::new();
    for a in attempts {
        groups.entry((a.cohort.as_str(), a.family.as_str(), a.complexity, a.difficulty, a.stage.as_str(), a.model.as_str(), a.effort.as_str())).or_default().push(a);
    }
    groups.into_iter().map(|((cohort, family, complexity, difficulty, stage, model, effort), rows)| {
        let mut outcomes = BTreeMap::new();
        let (mut passed, mut scored, mut measured, mut total_tokens, mut timed, mut total_ms) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
        for a in rows {
            bump(&mut outcomes, a.verdict.map_or(a.state.as_str(), Verdict::as_str));
            inc(&mut passed, accepted(a));
            inc(&mut scored, matches!(a.verdict, Some(v) if v.is_scored()));
            if let Some(t) = a.tokens { measured = measured.saturating_add(1); total_tokens = total_tokens.saturating_add(t.get()); }
            if let Some(d) = a.duration { timed = timed.saturating_add(1); total_ms = total_ms.saturating_add(d.get()); }
        }
        SummaryRow {
            cohort: cohort.to_owned(), family: family.to_owned(), complexity, difficulty,
            stage: stage.to_owned(), model: model.to_owned(), effort: effort.to_owned(),
            passed, scored, outcomes, measured, total_tokens: (measured > 0).then_some(total_tokens),
            timed, total_ms: (timed > 0).then_some(total_ms),
        }
    }).collect()
}

/// Filters projected events according to [`LookupFilters`], matching `hub.py:lookup`.
pub fn lookup(events: &[EventRecord], filters: &LookupFilters, worker: bool) -> Result<LookupResult, CoreError> {
    let query_cf = filters.query.as_deref().map(str::to_lowercase);
    let found: Vec<Attempt> = project_attempts(events)?.into_iter().filter(|a| {
        !(worker && is_holdout(a))
            && !filters.operation.as_deref().is_some_and(|op| a.operation.as_deref() != Some(op))
            && !filters.family.as_deref().is_some_and(|f| a.family != f)
            && !filters.complexity.is_some_and(|c| a.complexity != c)
            && !filters.difficulty.is_some_and(|d| a.difficulty != d)
            && !filters.stage.as_deref().is_some_and(|s| a.stage.as_str() != s)
            && !filters.cohort.as_deref().is_some_and(|c| a.cohort.as_str() != c)
            && filters.tags.iter().all(|t| a.tags.iter().any(|x| x == t))
            && query_cf.as_deref().is_none_or(|q| attempt_matches_query(a, q))
    }).collect();
    let summary = summarize(&found);
    Ok(LookupResult {
        through: last_seq(events), matches: to_u64(found.len()),
        evidence: if found.is_empty() { "unknown" } else { "observations only" },
        summary, attempts: found,
    })
}

/// Formats a compact human-readable brief matching `hub.py:brief`.
pub fn format_brief(project: &str, result: &LookupResult) -> String {
    let header = format!("{project} | {} attempts | through receipt {}", result.matches, result.through);
    if result.matches == 0 { return format!("{header}\nNo matching evidence. Performance unknown."); }
    let mut lines = vec![header, "Cohort     Family       C/D  Stage        Model + effort               Pass   Tokens (coverage)".to_string()];
    for r in &result.summary {
        let total_rows: u64 = r.outcomes.values().sum();
        let sc = format!("{}/{}", r.complexity, r.difficulty);
        let wk = format!("{} {}", r.model, r.effort);
        let ps = if r.scored > 0 { format!("{}/{}", r.passed, r.scored) } else { "-".to_string() };
        let tk = r.total_tokens.filter(|_| r.measured > 0).map_or_else(|| "?".to_string(), format_u64_commas);
        lines.push(format!("{:<10} {:<12} {:<4} {:<12} {:<28} {:<6} {tk} ({}/{total_rows})", r.cohort, r.family, sc, r.stage, wk, ps, r.measured));
    }
    lines.push("Pass counts exclude pending and environment. Tokens include measured misses.".to_string());
    for a in result.attempts.iter().filter(|a| matches!(a.cohort, Cohort::Live | Cohort::Research)) {
        let latest = a.review.or(a.submission).unwrap_or(a.attempt).get();
        let outcome = a.verdict.map_or(a.state.as_str(), Verdict::as_str);
        lines.push(format!("\n{} | attempt {} | {outcome} (receipt {latest})", a.task, a.attempt.get()));
    }
    lines.join("\n")
}

/// Formats a compact routing packet matching `hub.py:packet`.
pub fn format_packet(project: &str, result: &LookupResult, family: &str, complexity: u8, difficulty: u8) -> String {
    let hdr = format!("{project} {family} {complexity}/{difficulty} through {} | {} attempts", result.through, result.matches);
    if result.matches == 0 { return format!("{hdr} | unknown"); }
    let mut lines = vec![hdr, "cohort stage model effort pass/scored tokens(coverage) seconds(coverage)".to_string()];
    for r in &result.summary {
        let n: u64 = r.outcomes.values().sum();
        let ps = if r.scored > 0 { format!("{}/{}", r.passed, r.scored) } else { "?".to_string() };
        let tk = r.total_tokens.filter(|_| r.measured > 0).map_or_else(|| "?".to_string(), |t| format!("{t}({}/{n})", r.measured));
        let sec = r.total_ms.filter(|_| r.timed > 0).map_or_else(|| "?".to_string(), |ms| format!("{}({}/{n})", ms / 1_000, r.timed));
        lines.push(format!("{} {} {} {} {ps} {tk} {sec}", r.cohort, r.stage, r.model, r.effort));
    }
    lines.push("Unknown = ?. Costs include measured misses. Retries may have feedback.".to_string());
    lines.join("\n")
}

/// Lane workload counts for [`InboxSummary`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneCounts {
    #[doc = "Active working tasks."] pub working: u64,
    #[doc = "Submitted tasks awaiting review."] pub pending: u64,
    #[doc = "Reviewed tasks that are not accepted."] pub unresolved: u64,
}

/// Pure inbox status summary matching `hub.py:inbox` and `pending_live`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxSummary {
    #[doc = "Latest sequence included."] pub through: i64,
    #[doc = "Cutoff sequence requested."] pub after: i64,
    #[doc = "Event-kind counts after `after`."] pub changes: BTreeMap<String, u64>,
    #[doc = "Evidence status (`\"recorded\"` or `\"unknown\"`)."] pub evidence: &'static str,
    #[doc = "Live unpaired lane counts."] pub live: LaneCounts,
    #[doc = "Compact research lane counts."] pub research: LaneCounts,
    #[doc = "Paired evaluation lane counts."] pub paired: LaneCounts,
    #[doc = "Count of unpaired live pending submissions."] pub pending_live_count: u64,
}

/// Computes an [`InboxSummary`] from the event log, matching `hub.py:inbox`.
pub fn inbox_summary(events: &[EventRecord], after: i64) -> Result<InboxSummary, CoreError> {
    if after != 0 && !events.iter().any(|e| e.seq.get() == after) {
        return Err(CoreError::InvalidState("Use a prior receipt in this project at or before the selected cutoff".to_string()));
    }
    Ok(inbox_from_attempts(events, &project_attempts(events)?, after))
}

fn inbox_from_attempts(events: &[EventRecord], attempts: &[Attempt], after: i64) -> InboxSummary {
    let (mut latest, mut paired_tasks): (BTreeMap<&str, &Attempt>, BTreeSet<&str>) = (BTreeMap::new(), BTreeSet::new());
    for a in attempts.iter().filter(|a| matches!(a.cohort, Cohort::Live | Cohort::Research)) {
        latest.insert(a.task.as_str(), a);
        if a.has_series { paired_tasks.insert(a.task.as_str()); }
    }
    let (mut live, mut research, mut paired) = (LaneCounts::default(), LaneCounts::default(), LaneCounts::default());
    for (&task, &a) in &latest {
        let lane = if paired_tasks.contains(task) { &mut paired } else if a.cohort == Cohort::Research { &mut research } else { &mut live };
        match a.state {
            AttemptState::Working => lane.working = lane.working.saturating_add(1),
            AttemptState::Pending => lane.pending = lane.pending.saturating_add(1),
            AttemptState::Reviewed if !accepted(a) => lane.unresolved = lane.unresolved.saturating_add(1),
            AttemptState::Reviewed => {}
        }
    }
    let mut changes = BTreeMap::new();
    for ev in events.iter().filter(|e| e.seq.get() > after) { bump(&mut changes, &ev.kind); }
    InboxSummary {
        through: last_seq(events), after, changes,
        evidence: if events.is_empty() { "unknown" } else { "recorded" },
        live, research, paired, pending_live_count: to_u64(pending_live(attempts).len()),
    }
}

/// Independent evidence counts matching `analytics.py:evidence_counts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceCounts {
    #[doc = "Total linked task units."] pub units: u64,
    #[doc = "Units where every member has a scored first attempt."] pub grouped_starts: u64,
    #[doc = "Scored units where every first attempt passed."] pub grouped_passes: u64,
    #[doc = "Units where every member ended accepted."] pub accepted_units: u64,
    #[doc = "Extra tasks merged into existing units."] pub linked_tasks: u64,
    #[doc = "Tasks lacking known `objective` and `input_digest`."] pub unlinked_tasks: u64,
    #[doc = "Distinct known source groups."] pub source_groups: u64,
}

/// Aggregate work metrics matching `analytics.py:metrics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkMetrics {
    #[doc = "Total task histories."] pub tasks: u64,
    #[doc = "Total attempts."] pub attempts: u64,
    #[doc = "Tasks with a scored first attempt."] pub starts: u64,
    #[doc = "Scored first attempts accepted."] pub first_pass: u64,
    #[doc = "Attempts flagged critical."] pub critical: u64,
    #[doc = "Attempts flagged reopened."] pub reopened: u64,
    #[doc = "Tasks ending accepted."] pub accepted: u64,
    #[doc = "Unreviewed attempts."] pub pending: u64,
    #[doc = "Tasks not ending accepted."] pub unresolved: u64,
    #[doc = "Attempts with verdict `environment`."] pub environment: u64,
    #[doc = "Token-measured attempts."] pub measured: u64,
    #[doc = "Total tokens across measured attempts, if any."] pub tokens: Option<u64>,
    #[doc = "Total retry-stage tokens across measured attempts, if any."] pub retry_tokens: Option<u64>,
    #[doc = "Tokens per accepted task when all attempts are measured and reviewed."] pub tokens_per_accept: Option<u64>,
    #[doc = "Tasks with complete duration measurements."] pub timed: u64,
    #[doc = "Median task duration in milliseconds."] pub median_ms: Option<u64>,
    #[doc = "Laplace pass estimate (`(first_pass + 1) / (starts + 2)`)."] #[serde(serialize_with = "serialize_opt_fixed3")] pub estimated_pass: Option<FixedDecimal3>,
}

/// Per-class priority row inside [`ScorecardReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClassPriorityRow {
    #[doc = "Family label."] pub family: String,
    #[doc = "Complexity score."] pub complexity: u8,
    #[doc = "Difficulty score."] pub difficulty: u8,
    #[doc = "Operation label (`\"unknown\"` when unset)."] pub operation: String,
    #[doc = "Role label."] pub role: String,
    #[doc = "Sources label."] pub sources: String,
    #[doc = "Aggregate metrics for complete linked units in this class."] pub metrics: WorkMetrics,
    #[doc = "Evidence counts for complete linked units in this class."] pub evidence: EvidenceCounts,
    #[doc = "Tasks excluded to preserve whole linked units."] pub excluded_tasks: u64,
    #[doc = "Recovery cost breakdown."] pub recovery: RecoveryStats,
}

/// Unreviewed attempt item listed in [`ScorecardReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingItem {
    #[doc = "Task key."] pub task: String,
    #[doc = "Submission receipt or opening attempt sequence ID."] pub receipt: i64,
    #[doc = "Attempt state label."] pub state: String,
}

/// Full scorecard matching `analytics.py:report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScorecardReport {
    #[doc = "Latest ledger sequence included."] pub through: i64,
    #[doc = "Active routing policy identifier."] pub policy: &'static str,
    #[doc = "Overall work metrics."] pub work: WorkMetrics,
    #[doc = "Overall evidence counts."] pub evidence: EvidenceCounts,
    #[doc = "Overall recovery costs."] pub recovery: RecoveryStats,
    #[doc = "Total linked objectives."] pub objectives: u64,
    #[doc = "Total accepted objectives."] pub accepted_objectives: u64,
    #[doc = "Tokens per accepted objective when complete."] pub tokens_per_objective: Option<u64>,
    #[doc = "Priority-sorted class breakdown."] pub priority: Vec<ClassPriorityRow>,
    #[doc = "Unreviewed items."] pub pending: Vec<PendingItem>,
}

/// Computes the project scorecard report matching `analytics.py:report`.
pub fn scorecard_report(events: &[EventRecord]) -> Result<ScorecardReport, CoreError> {
    Ok(build_scorecard(events, &project_attempts(events)?))
}

/// Query passed to [`suggest_decision`].
#[derive(Debug, Clone, Default)]
pub struct DecisionQuery<'a> {
    #[doc = "Task family."] pub family: &'a str,
    #[doc = "Complexity score (`1..=5`)."] pub complexity: u8,
    #[doc = "Difficulty score (`1..=5`)."] pub difficulty: u8,
    #[doc = "Optional operation label."] pub operation: Option<&'a str>,
    #[doc = "Optional role label."] pub role: Option<&'a str>,
    #[doc = "Optional sources label."] pub sources: Option<&'a str>,
    #[doc = "Optional risk label."] pub risk: Option<&'a str>,
    #[doc = "Optional profile label."] pub profile: Option<&'a str>,
    #[doc = "Optional objective to withhold from training history."] pub objective: Option<&'a str>,
    #[doc = "Optional input digest to withhold from training history."] pub input_digest: Option<&'a str>,
    #[doc = "Optional source group to withhold from training history."] pub source_group: Option<&'a str>,
    #[doc = "Optional remaining token allowance."] pub remaining_tokens: Option<u64>,
    #[doc = "Optional remaining capacity percentage."] pub capacity: Option<u8>,
}

/// Output of [`suggest_decision`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DecisionResult {
    #[doc = "Latest ledger sequence included."] pub through: i64,
    #[doc = "Count of historical tasks excluded to avoid leakage."] pub related_excluded: u64,
    #[doc = "Underlying `shadow-3` recommendation result."] pub recommendation: RecommendResult,
}

/// Generates a leakage-separated routing suggestion matching `analytics.py:decision`.
pub fn suggest_decision(events: &[EventRecord], query: &DecisionQuery<'_>, now_secs: i64) -> Result<DecisionResult, CoreError> {
    let histories = collect_histories(&project_attempts(events)?, false);
    let total = histories.len();
    fn one(v: Option<&str>) -> BTreeSet<&str> { v.filter(|s| is_known(Some(s))).into_iter().collect() }
    let sep_indices = separate(&histories, &one(query.objective), &one(query.input_digest), &one(query.source_group));
    let pop = take_indices(histories, &sep_indices);
    let comp_indices: Vec<usize> = pop.iter().enumerate().filter_map(|(i, h)| {
        h.first().filter(|f| f.family == query.family && f.complexity == query.complexity && f.difficulty == query.difficulty).map(|_| i)
    }).collect();
    let rec = recommend(&pop, &comp_indices, &RecommendQuery {
        operation: query.operation, role: query.role, sources: query.sources, risk: query.risk,
        profile: query.profile, remaining_tokens: query.remaining_tokens, capacity: query.capacity,
    }, now_secs);
    Ok(DecisionResult { through: last_seq(events), related_excluded: to_u64(total.saturating_sub(pop.len())), recommendation: rec })
}

/// One prioritized class evaluation opportunity matching `analytics.py:prioritize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PriorityOpportunity {
    #[doc = "Family label."] pub family: String,
    #[doc = "Complexity score."] pub complexity: u8,
    #[doc = "Difficulty score."] pub difficulty: u8,
    #[doc = "Operation label."] pub operation: String,
    #[doc = "Role label."] pub role: String,
    #[doc = "Sources label."] pub sources: String,
    #[doc = "Independent grouped starts."] pub starts: u64,
    #[doc = "Raw task starts."] pub task_starts: u64,
    #[doc = "First-pass misses (`starts - passes`)."] pub misses: u64,
    #[doc = "Measured retry tokens."] pub measured_retry_tokens: Option<u64>,
    #[doc = "Prioritization rationale."] pub reason: &'static str,
    #[doc = "Estimated paired allowance tokens."] pub paired_allowance: u64,
    #[doc = "True if eligible and fits within remaining budget."] pub within_plan: bool,
}

/// Output of [`prioritize`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrioritizeResult {
    #[doc = "Unallocated tokens remaining after eligible allowances."] pub remaining: u64,
    #[doc = "Prioritized opportunities."] pub priorities: Vec<PriorityOpportunity>,
}

/// Computes prioritized evaluation opportunities matching `analytics.py:prioritize`.
pub fn prioritize(scorecard: &ScorecardReport, mut remaining_tokens: u64) -> PrioritizeResult {
    let mut priorities = Vec::new();
    for r in scorecard.priority.iter().filter(|r| r.evidence.grouped_starts > 0) {
        let (n, wins) = (r.evidence.grouped_starts, r.evidence.grouped_passes);
        let rhs = u128::from(n.saturating_add(3)).saturating_mul(u128::from(MIN_PASS_BPS));
        let sens = u128::from(wins.saturating_add(1)).saturating_mul(10_000) < rhs
            && u128::from(wins.saturating_add(2)).saturating_mul(10_000) >= rhs;
        let reason = if n < MIN_STARTS { "gather labels" }
            else if sens { "quality decision sensitive to one more observation" }
            else if r.metrics.retry_tokens.is_some_and(|rt| rt >= DEFAULT_PAIRED_BASE_TOKENS) { "compare a cheaper repair or a clearer contract" }
            else { "hold until drift or a new error" };
        let mean_tok = (r.metrics.tokens.unwrap_or(0) / r.metrics.measured.max(1)).max(DEFAULT_PAIRED_BASE_TOKENS);
        let num = u128::from(mean_tok).saturating_mul(2).saturating_mul(u128::from(n.saturating_mul(2).saturating_add(3).saturating_sub(wins)));
        let al = div_round_u64(num, u128::from(n.saturating_add(2)));
        let elig = !reason.starts_with("hold") && al <= remaining_tokens;
        if elig { remaining_tokens = remaining_tokens.saturating_sub(al); }
        priorities.push(PriorityOpportunity {
            family: r.family.clone(), complexity: r.complexity, difficulty: r.difficulty,
            operation: r.operation.clone(), role: r.role.clone(), sources: r.sources.clone(),
            starts: n, task_starts: r.metrics.starts, misses: n.saturating_sub(wins),
            measured_retry_tokens: r.metrics.retry_tokens, reason, paired_allowance: al, within_plan: elig,
        });
    }
    PrioritizeResult { remaining: remaining_tokens, priorities }
}

/// Pure outcomes summary across linked objectives matching `analytics.py:objectives`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutcomesSummary {
    #[doc = "Total linked objectives."] pub objectives: u64,
    #[doc = "Accepted objectives."] pub accepted: u64,
    #[doc = "Total tasks."] pub tasks: u64,
    #[doc = "Total attempts."] pub attempts: u64,
    #[doc = "Pending objectives."] pub pending: u64,
    #[doc = "Scored objectives."] pub scored: u64,
    #[doc = "Objectives accepted on first attempt."] pub first_pass: u64,
    #[doc = "Objectives with any critical flag."] pub critical: u64,
    #[doc = "Objectives with any reopened flag."] pub reopened: u64,
    #[doc = "Objectives not ending accepted."] pub unresolved: u64,
    #[doc = "Objectives missing known `objective` and `input_digest`."] pub task_fallbacks: u64,
    #[doc = "First-pass rate in basis points (`0..=10_000`)."] pub first_pass_bps: Option<u32>,
    #[doc = "Acceptance rate in basis points (`0..=10_000`)."] pub acceptance_rate_bps: Option<u32>,
    #[doc = "Recovery cost breakdown."] pub recovery: RecoveryStats,
    #[doc = "Duration distribution in milliseconds."] pub duration_ms: Distribution,
    #[doc = "Tokens per accepted objective (when no pending objectives)."] pub tokens_per_accept: Option<u64>,
    #[doc = "Fresh tokens per accepted objective (when no pending objectives)."] pub fresh_per_accept: Option<u64>,
    #[doc = "Total correction events recorded."] pub corrections: u64,
}

/// Computes an [`OutcomesSummary`] directly from the event log.
pub fn outcomes_summary(events: &[EventRecord]) -> Result<OutcomesSummary, CoreError> {
    let hs = collect_histories(&project_attempts(events)?, false);
    let parents = linked_units(&hs);
    let (mut acc_cnt, mut tasks_cnt, mut att_cnt, mut pend_cnt) = (0u64, 0u64, 0u64, 0u64);
    let (mut scored_cnt, mut fp_cnt, mut crit_cnt, mut reop_cnt, mut fallbacks) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut dur_vals, mut tok_sum, mut tok_all, mut fresh_sum, mut fresh_all) = (Vec::with_capacity(parents.len()), 0u64, true, 0u64, true);

    for u in &parents {
        let (mut o_acc, mut o_pend, mut o_scored, mut o_fp, mut o_crit, mut o_reop) = (true, false, true, true, false, false);
        let (mut o_dur, mut o_dur_ok, mut o_tok, mut o_tok_ok, mut o_fresh, mut o_fresh_ok) = (0u64, true, 0u64, true, 0u64, true);
        tasks_cnt = tasks_cnt.saturating_add(to_u64(u.len()));
        inc(&mut fallbacks, u.first().and_then(|&i| hs.get(i)?.first()).is_some_and(|f| !is_known(f.objective.as_deref()) && !is_known(f.input_digest.as_deref())));
        for h in u.iter().filter_map(|&idx| hs.get(idx)) {
            att_cnt = att_cnt.saturating_add(to_u64(h.len()));
            o_acc &= h.last().is_some_and(accepted);
            match first_scored(h) { Some(fs) => o_fp &= accepted(fs), None => { o_scored = false; o_fp = false; } }
            for a in h {
                o_pend |= a.state != AttemptState::Reviewed;
                o_crit |= a.critical;
                o_reop |= a.reopened;
                match a.duration { Some(d) => o_dur = o_dur.saturating_add(d.get()), None => o_dur_ok = false }
                match a.tokens { Some(t) => o_tok = o_tok.saturating_add(t.get()), None => o_tok_ok = false }
                match a.fresh { Some(f) => o_fresh = o_fresh.saturating_add(f.get()), None => o_fresh_ok = false }
            }
        }
        inc(&mut acc_cnt, o_acc); inc(&mut pend_cnt, o_pend); inc(&mut scored_cnt, o_scored);
        inc(&mut fp_cnt, o_fp); inc(&mut crit_cnt, o_crit); inc(&mut reop_cnt, o_reop);
        dur_vals.push(o_dur_ok.then_some(o_dur));
        if o_tok_ok { tok_sum = tok_sum.saturating_add(o_tok); } else { tok_all = false; }
        if o_fresh_ok { fresh_sum = fresh_sum.saturating_add(o_fresh); } else { fresh_all = false; }
    }

    let obj_total = to_u64(parents.len());
    let settled = acc_cnt > 0 && pend_cnt == 0 && obj_total > 0;
    Ok(OutcomesSummary {
        objectives: obj_total, accepted: acc_cnt, tasks: tasks_cnt, attempts: att_cnt,
        pending: pend_cnt, scored: scored_cnt, first_pass: fp_cnt, critical: crit_cnt,
        reopened: reop_cnt, unresolved: obj_total.saturating_sub(acc_cnt), task_fallbacks: fallbacks,
        first_pass_bps: (scored_cnt > 0).then(|| ratio_bps(fp_cnt, scored_cnt)),
        acceptance_rate_bps: (obj_total > 0).then(|| ratio_bps(acc_cnt, obj_total)),
        recovery: recovery_costs(&hs, &parents), duration_ms: distribution(&dur_vals),
        tokens_per_accept: (tok_all && settled).then(|| div_round_u64(u128::from(tok_sum), u128::from(acc_cnt))),
        fresh_per_accept: (fresh_all && settled).then(|| div_round_u64(u128::from(fresh_sum), u128::from(acc_cnt))),
        corrections: to_u64(events.iter().filter(|e| e.kind == "correct").count()),
    })
}

/// Evaluation metrics for a ranker policy inside [`CompareRankersResult`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RankerScore {
    #[doc = "Paired objectives evaluated."] pub objectives: u64,
    #[doc = "Accepted outcomes."] pub accepted: u64,
    #[doc = "Mean Brier score in micro-units (`10^-6`)."] pub brier_micro: Option<u64>,
    #[doc = "Mean tokens per accepted objective."] pub tokens_per_accept: Option<u64>,
}

/// Output of [`compare_rankers`] matching `analytics.py:compare_rankers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompareRankersResult {
    #[doc = "Eligible training tasks."] pub training_tasks: u64,
    #[doc = "Holdout tasks found."] pub holdout_tasks: u64,
    #[doc = "Holdout objectives grouped for comparison."] pub paired_objectives: u64,
    #[doc = "Holdout tasks lacking known `objective` or `source_group`."] pub ungrouped_holdout_tasks: u64,
    #[doc = "Exclusion reason counts."] pub excluded: BTreeMap<String, u64>,
    #[doc = "Observed prediction counts per ranker policy."] pub observed_predictions: BTreeMap<String, u64>,
    #[doc = "Paired score for `shadow-3` rules ranker."] pub rules: Option<RankerScore>,
    #[doc = "Paired score for neighbor ranker."] pub neighbors: Option<RankerScore>,
    #[doc = "Fixed decision label pending independent gate."] pub decision: &'static str,
}

/// Compares `shadow-3` rules against the integer neighbor ranker on paired holdout objectives.
pub fn compare_rankers(attempts: &[Attempt]) -> CompareRankersResult {
    let (holdouts, non_holdouts): (Vec<_>, Vec<_>) = collect_histories(attempts, true).into_iter().partition(|h| h.first().is_some_and(is_holdout));
    let (mut w_obj, mut w_dig, mut w_grp) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for f in holdouts.iter().filter_map(|h| h.first()) {
        if let Some(o) = f.objective.as_deref().filter(|s| is_known(Some(s))) { w_obj.insert(o); }
        if let Some(d) = f.input_digest.as_deref().filter(|s| is_known(Some(s))) { w_dig.insert(d); }
        if let Some(g) = f.source_group.as_deref().filter(|s| is_known(Some(s))) { w_grp.insert(g); }
    }
    let sep_idx = separate(&non_holdouts, &w_obj, &w_dig, &w_grp);
    let sep = take_indices(non_holdouts, &sep_idx);
    let sep_units = linked_units(&sep);
    let eligible_sel: BTreeSet<usize> = sep.iter().enumerate().filter_map(|(i, h)| {
        let f = h.first()?;
        (is_known(f.source_group.as_deref()) && is_known(f.objective.as_deref()) && is_known(f.input_digest.as_deref())).then_some(i)
    }).collect();
    let train_idx = whole_groups(&eligible_sel, &sep_units);
    let train = take_indices(sep, &train_idx);
    let train_units = linked_units(&train);
    let train_t2u = build_task_to_unit(&train_units, train.len());

    let mut paired: BTreeMap<&str, Vec<&Vec<Attempt>>> = BTreeMap::new();
    for h in &holdouts {
        let Some(f) = h.first().filter(|f| is_known(f.source_group.as_deref())) else { continue };
        if let Some(obj) = f.objective.as_deref().filter(|s| is_known(Some(s))) {
            paired.entry(obj).or_default().push(h);
        }
    }
    let mut digest_counts: BTreeMap<&str, u64> = BTreeMap::new();
    for sample in paired.values() {
        for d in sample.iter().filter_map(|h| h.first()?.input_digest.as_deref()).collect::<BTreeSet<_>>() { *digest_counts.entry(d).or_insert(0) += 1; }
    }

    let (mut excluded, mut avail) = (BTreeMap::new(), BTreeMap::new());
    let (mut rules_scores, mut neigh_scores) = (Vec::new(), Vec::new());
    let grouped_holdout_count: usize = paired.values().map(Vec::len).sum();
    for sample in paired.values() {
        let Some(row) = sample.first().and_then(|h| h.first()) else { continue; };
        let actual: BTreeMap<(&str, &str), &Vec<Attempt>> = sample.iter().filter_map(|&h| h.first().map(|f| ((f.model.as_str(), f.effort.as_str()), h))).collect();
        if let Some(reason) = holdout_exclusion(sample, row, &digest_counts, &actual) { bump(&mut excluded, reason); continue; }
        let cutoff = sample.iter().filter_map(|h| h.first().map(|a| a.attempt.get())).min().unwrap_or(0);
        let earlier_sel: BTreeSet<usize> = train.iter().enumerate().filter_map(|(i, h)| {
            h.iter().all(|a| a.state == AttemptState::Reviewed && a.review.unwrap_or(a.attempt).get() < cutoff).then_some(i)
        }).collect();
        let earlier_units = whole_units_indexed(&earlier_sel, &train_units, &train_t2u);
        let earlier_unf = unfinished_siblings(&train, &earlier_units);
        let earlier_t2u = build_task_to_unit(&earlier_units, train.len());
        let comp_idx: Vec<usize> = earlier_units.iter().flatten().copied().filter(|&i| {
            train.get(i).and_then(|h| h.first()).is_some_and(|f| f.family == row.family && f.complexity == row.complexity && f.difficulty == row.difficulty)
        }).collect();
        let now_secs = row.resolved_at_epoch.or(row.reviewed_epoch).unwrap_or(0);
        fn known(s: &str) -> Option<&str> { is_known(Some(s)).then_some(s) }
        let r_pick = recommend_with_units(&train, &comp_idx, &RecommendQuery {
            operation: row.operation.as_deref(), role: known(row.role.as_str()), sources: known(row.sources.as_str()),
            risk: known(row.risk.as_str()), profile: known(row.profile.as_str()), ..Default::default()
        }, now_secs, &earlier_units, &earlier_unf, &earlier_t2u).recommendation.map(|c| {
            (c.model, c.effort, parse_scaled_decimal(&c.estimated_pass, 3).ok().and_then(|v| u32::try_from(v).ok()).unwrap_or(0))
        });
        let n_pick = neighbor_rank(&train, &earlier_units, &earlier_unf, &earlier_t2u, row, now_secs);
        let r_hit = r_pick.as_ref().is_some_and(|(m, e, _)| actual.contains_key(&(m.as_str(), e.as_str())));
        let n_hit = n_pick.as_ref().is_some_and(|(m, e, _)| actual.contains_key(&(m.as_str(), e.as_str())));
        if r_hit { bump(&mut avail, "rules"); }
        if n_hit { bump(&mut avail, "neighbors"); }
        if !r_hit || !n_hit { bump(&mut excluded, "no paired prediction"); continue; }
        let (Some((rm, re, rp)), Some((nm, ne, np))) = (r_pick, n_pick) else { continue };
        if let (Some(rh), Some(nh)) = (actual.get(&(rm.as_str(), re.as_str())), actual.get(&(nm.as_str(), ne.as_str()))) {
            rules_scores.push(score_pick(rh, rp));
            neigh_scores.push(score_pick(nh, np));
        }
    }
    CompareRankersResult {
        training_tasks: to_u64(train.len()), holdout_tasks: to_u64(holdouts.len()),
        paired_objectives: to_u64(paired.len()), ungrouped_holdout_tasks: to_u64(holdouts.len().saturating_sub(grouped_holdout_count)),
        excluded, observed_predictions: avail, rules: aggregate_ranker_score(&rules_scores),
        neighbors: aggregate_ranker_score(&neigh_scores), decision: "retain rules pending independent gate",
    }
}

fn holdout_exclusion(sample: &[&Vec<Attempt>], row: &Attempt, digest_counts: &BTreeMap<&str, u64>, actual: &BTreeMap<(&str, &str), &Vec<Attempt>>) -> Option<&'static str> {
    if sample.iter().any(|h| changed_retry(h)) { return Some("changed retry"); }
    let Some(dig) = row.input_digest.as_deref().filter(|s| is_known(Some(s))) else { return Some("unmatched"); };
    if sample.iter().any(|h| h.first().is_none_or(|f| {
        f.input_digest.as_deref() != Some(dig) || f.source_group != row.source_group || f.family != row.family
            || f.complexity != row.complexity || f.difficulty != row.difficulty || f.operation != row.operation
            || f.role != row.role || f.sources != row.sources || f.profile != row.profile
    })) { return Some("unmatched"); }
    if digest_counts.get(dig).copied().unwrap_or(0) > 1 { return Some("repeated holdout input"); }
    if actual.len() < 2 || actual.len() != sample.len() { return Some("missing distinct settings"); }
    if sample.iter().any(|h| h.iter().any(|a| a.state != AttemptState::Reviewed || a.tokens.is_none()) || h.last().is_some_and(|a| a.verdict == Some(Verdict::Environment))) {
        return Some("incomplete");
    }
    None
}

/// One row of [`ArchiveRankersResult`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveComparisonRow {
    #[doc = "Cohort label (`matched`, `eligible`, or `historical`)."] pub cohort: String,
    #[doc = "Family label."] pub family: String,
    #[doc = "Model identifier."] pub model: String,
    #[doc = "Effort identifier."] pub effort: String,
    #[doc = "Total cases."] pub cases: u64,
    #[doc = "Scored cases."] pub scored: u64,
    #[doc = "Passed cases."] pub passed: u64,
    #[doc = "Token-measured cases."] pub measured: u64,
    #[doc = "Tokens per accepted case, when fully measured."] pub tokens_per_accept: Option<u64>,
    #[doc = "Fresh-token-measured cases."] pub fresh_measured: u64,
    #[doc = "Fresh tokens per accepted case, when fully measured."] pub fresh_per_accept: Option<u64>,
    #[doc = "Duration-measured cases."] pub timed: u64,
    #[doc = "Duration in ms per accepted case, when fully measured."] pub ms_per_accept: Option<u64>,
}

/// Output of [`archive_rankers`] matching `analytics.py:archive_rankers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchiveRankersResult {
    #[doc = "Latest ledger sequence included."] pub through: i64,
    #[doc = "Retrospective disclaimer status."] pub status: &'static str,
    #[doc = "Unique comparison inputs."] pub inputs: u64,
    #[doc = "Total observations across comparison inputs."] pub observations: u64,
    #[doc = "Per-`(cohort, family, setting)` breakdown rows."] pub comparisons: Vec<ArchiveComparisonRow>,
    #[doc = "Always `false` for retrospective archives."] pub eligible_for_pilot: bool,
}

/// Summarizes retrospective comparison archives matching `analytics.py:archive_rankers`.
pub fn archive_rankers(events: &[EventRecord]) -> Result<ArchiveRankersResult, CoreError> {
    let attempts = project_attempts(events)?;
    type CompKey<'a> = (&'a str, &'a str, u8, u8, &'a str, &'a str);
    let mut comps: BTreeMap<CompKey<'_>, BTreeMap<(&str, &str), &Attempt>> = BTreeMap::new();
    for a in attempts.iter().filter(|a| matches!(a.cohort, Cohort::Matched | Cohort::Eligible | Cohort::Historical)) {
        let key = (a.cohort.as_str(), a.family.as_str(), a.complexity, a.difficulty, a.profile.as_str(), a.input_digest.as_deref().unwrap_or(a.task.as_str()));
        if comps.entry(key).or_default().insert((a.model.as_str(), a.effort.as_str()), a).is_some() {
            return Err(CoreError::InvalidState("Ambiguous duplicate setting on a comparison input".to_string()));
        }
    }
    let mut inv: BTreeMap<(&str, &str, &str, &str), Vec<&Attempt>> = BTreeMap::new();
    let mut observations = 0u64;
    for ((cohort, family, _, _, _, _), res) in &comps {
        for (&(model, effort), &a) in res { observations = observations.saturating_add(1); inv.entry((cohort, family, model, effort)).or_default().push(a); }
    }
    let comparisons = inv.into_iter().map(|((cohort, family, model, effort), rows)| {
        let cases = to_u64(rows.len());
        let scored = to_u64(rows.iter().filter(|a| matches!(a.verdict, Some(v) if v.is_scored())).count());
        let passed = to_u64(rows.iter().filter(|a| accepted(a)).count());
        let ((measured, tok_sum), (fresh_measured, fresh_sum), (timed, ms_sum)) =
            (sum_field(&rows, |a| a.tokens.map(|t| t.get())), sum_field(&rows, |a| a.fresh.map(|t| t.get())), sum_field(&rows, |a| a.duration.map(|d| d.get())));
        let per_acc = |cnt, sum| (cnt == cases && scored == cases && passed > 0).then(|| div_round_u64(u128::from(sum), u128::from(passed)));
        ArchiveComparisonRow {
            cohort: cohort.to_owned(), family: family.to_owned(), model: model.to_owned(), effort: effort.to_owned(),
            cases, scored, passed, measured, tokens_per_accept: per_acc(measured, tok_sum),
            fresh_measured, fresh_per_accept: per_acc(fresh_measured, fresh_sum), timed, ms_per_accept: per_acc(timed, ms_sum),
        }
    }).collect();
    Ok(ArchiveRankersResult {
        through: last_seq(events), status: "retrospective only, independent source groups unknown",
        inputs: to_u64(comps.len()), observations, comparisons, eligible_for_pilot: false,
    })
}

/// First-attempt miss item inside [`WeeklyReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedMiss {
    #[doc = "Review or attempt sequence receipt ID."] pub receipt: i64,
    #[doc = "Task family."] pub family: String,
    #[doc = "Operation label, if recorded."] pub operation: Option<String>,
    #[doc = "Model identifier."] pub model: String,
    #[doc = "Effort identifier."] pub effort: String,
    #[doc = "Attempt count in the task history."] pub attempts: u64,
    #[doc = "Total tokens across all attempts, if completely measured."] pub tokens: Option<u64>,
    #[doc = "True if the task later ended accepted."] pub recovered: bool,
    #[doc = "True if the latest attempt is still unreviewed."] pub pending: bool,
}

/// Weekly operational review report matching `analytics.py:weekly_report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WeeklyReport {
    #[doc = "Latest ledger sequence included."] pub through: i64,
    #[doc = "Evidence status (`\"recorded\"` or `\"unknown\"`)."] pub evidence: &'static str,
    #[doc = "Active routing policy identifier."] pub policy: &'static str,
    #[doc = "Exclusive start of the 7-day window (Unix epoch seconds)."] pub since_exclusive_epoch: i64,
    #[doc = "Inclusive end of the 7-day window (Unix epoch seconds)."] pub until_epoch: i64,
    #[doc = "Window miss coverage counts."] pub window_coverage: BTreeMap<String, u64>,
    #[doc = "Count of first-attempt misses reviewed inside the window."] pub misses: u64,
    #[doc = "Count of misses later recovered."] pub recovered_misses: u64,
    #[doc = "Count of misses lacking complete token measurements."] pub missing_tokens: u64,
    #[doc = "Total measured tokens across misses, when any exist."] pub measured_miss_tokens: Option<u64>,
    #[doc = "Highest-cost misses (capped to 3 unless `details == true`)."] pub highest_cost_misses: Vec<ReviewedMiss>,
    #[doc = "Count of misses omitted by the summary cap."] pub highest_cost_misses_omitted: u64,
    #[doc = "Total non-holdout tasks in snapshot."] pub snapshot_tasks: u64,
    #[doc = "Evidence counts across non-holdout tasks."] pub snapshot_evidence: EvidenceCounts,
    #[doc = "Count of holdout tasks in snapshot."] pub holdout_tasks: u64,
    #[doc = "Count of tasks missing known `operation`, `role`, `sources`, or `profile`."] pub incomplete_class: u64,
    #[doc = "Current open live lane counts."] pub open_work_live: LaneCounts,
    #[doc = "Current open research lane counts."] pub open_work_research: LaneCounts,
    #[doc = "Current open paired lane counts."] pub open_work_paired: LaneCounts,
    #[doc = "Count of classes held out from prioritization candidates."] pub excluded_classes: u64,
    #[doc = "Input comparison budget, when specified."] pub comparison_budget: Option<u64>,
    #[doc = "Remaining unallocated budget, when `comparison_budget` is `Some`."] pub unallocated: Option<u64>,
    #[doc = "Candidate classes (capped to 3 unless `details == true`)."] pub candidate_classes: Vec<PriorityOpportunity>,
    #[doc = "Count of candidate classes omitted by the summary cap."] pub candidate_classes_omitted: u64,
}

/// Builds a weekly review report matching `analytics.py:weekly_report`.
pub fn weekly_report(events: &[EventRecord], until_epoch: i64, details: bool, remaining_tokens: Option<u64>) -> Result<WeeklyReport, CoreError> {
    let since = until_epoch.checked_sub(WEEK_SECS).ok_or(CoreError::Overflow("weekly_report::since"))?;
    let attempts = project_attempts(events)?;
    let groups = collect_histories(&attempts, false);
    let (mut coverage, mut misses, mut recovered, mut missing_tok, mut meas_sum, mut any_meas) = (BTreeMap::new(), Vec::new(), 0u64, 0u64, 0u64, false);

    for h in &groups {
        let Some(s) = first_scored(h) else { bump(&mut coverage, "unscored"); continue; };
        let bucket = match s.reviewed_epoch {
            None => "missing_date",
            Some(at) if at > until_epoch => "future",
            Some(at) if at <= since => "earlier",
            Some(_) => "in_window",
        };
        bump(&mut coverage, bucket);
        if bucket != "in_window" || accepted(s) { continue; }
        let (tok, rec) = (sum_all_tokens(h), h.last().is_some_and(accepted));
        inc(&mut recovered, rec);
        match tok { Some(t) => { any_meas = true; meas_sum = meas_sum.saturating_add(t); } None => missing_tok = missing_tok.saturating_add(1) }
        misses.push(ReviewedMiss {
            receipt: s.review.unwrap_or(s.attempt).get(), family: s.family.clone(), operation: s.operation.clone(),
            model: s.model.clone(), effort: s.effort.clone(), attempts: to_u64(h.len()), tokens: tok,
            recovered: rec, pending: h.last().is_some_and(|a| a.state != AttemptState::Reviewed),
        });
    }
    misses.sort_by_key(|r| (r.tokens.is_none(), Reverse(r.tokens.unwrap_or(0)), r.receipt));
    let miss_total = to_u64(misses.len());
    let (top_misses, misses_omitted) = cap_items(misses, details);

    let scorecard = build_scorecard(events, &attempts);
    let pri = prioritize(&scorecard, remaining_tokens.unwrap_or(0));
    let pri_total = pri.priorities.len();
    let mut cands: Vec<PriorityOpportunity> = pri.priorities.into_iter().filter(|p| !p.reason.starts_with("hold")).collect();
    cands.sort_by_key(|p| !p.within_plan);
    let excluded_classes = to_u64(pri_total.saturating_sub(cands.len()));
    let (top_cands, cands_omitted) = cap_items(cands, details);

    let mut first_holdout: BTreeMap<(Cohort, &str), bool> = BTreeMap::new();
    for a in attempts.iter().filter(|a| matches!(a.cohort, Cohort::Live | Cohort::Production)) {
        first_holdout.entry((a.cohort, a.task.as_str())).or_insert_with(|| is_holdout(a));
    }
    let incomplete_class = to_u64(groups.iter().filter(|h| h.first().is_some_and(|f| {
        !is_known(f.operation.as_deref()) || f.role.as_str() == "unknown" || f.sources.as_str() == "unknown" || !is_known(Some(&f.profile))
    })).count());
    let inbox = inbox_from_attempts(events, &attempts, 0);

    Ok(WeeklyReport {
        through: last_seq(events), evidence: if events.is_empty() { "unknown" } else { "recorded" },
        policy: POLICY, since_exclusive_epoch: since, until_epoch, window_coverage: coverage,
        misses: miss_total, recovered_misses: recovered, missing_tokens: missing_tok,
        measured_miss_tokens: any_meas.then_some(meas_sum), highest_cost_misses: top_misses,
        highest_cost_misses_omitted: misses_omitted, snapshot_tasks: to_u64(groups.len()),
        snapshot_evidence: scorecard.evidence, holdout_tasks: to_u64(first_holdout.values().filter(|&&h| h).count()),
        incomplete_class, open_work_live: inbox.live, open_work_research: inbox.research, open_work_paired: inbox.paired,
        excluded_classes, comparison_budget: remaining_tokens, unallocated: remaining_tokens.map(|_| pri.remaining),
        candidate_classes: top_cands, candidate_classes_omitted: cands_omitted,
    })
}

fn build_scorecard(events: &[EventRecord], attempts: &[Attempt]) -> ScorecardReport {
    let tasks = collect_histories(attempts, false);
    let tu = linked_units(&tasks);
    let tu_map = build_task_to_unit(&tu, tasks.len());
    type ClassKey<'a> = (&'a str, u8, u8, &'a str, &'a str, &'a str);
    let mut classes: BTreeMap<ClassKey<'_>, Vec<usize>> = BTreeMap::new();
    for (idx, h) in tasks.iter().enumerate() {
        if let Some(f) = h.first() {
            classes.entry((f.family.as_str(), f.complexity, f.difficulty, f.operation.as_deref().unwrap_or("unknown"), f.role.as_str(), f.sources.as_str())).or_default().push(idx);
        }
    }
    let mut priority: Vec<ClassPriorityRow> = classes.into_iter().map(|((family, complexity, difficulty, operation, role, sources), idxs)| {
        let sc_units = whole_units_indexed(&idxs.iter().copied().collect(), &tu, &tu_map);
        let sc_idxs: Vec<usize> = sc_units.iter().flatten().copied().collect();
        ClassPriorityRow {
            family: family.to_owned(), complexity, difficulty, operation: operation.to_owned(),
            role: role.to_owned(), sources: sources.to_owned(), metrics: compute_metrics(&tasks, &sc_idxs),
            evidence: compute_evidence(&tasks, &sc_idxs, &sc_units),
            excluded_tasks: to_u64(idxs.len().saturating_sub(sc_idxs.len())), recovery: recovery_costs(&tasks, &sc_units),
        }
    }).collect();
    priority.sort_by_key(|r| (Reverse(r.metrics.retry_tokens.unwrap_or(0)), Reverse(r.metrics.unresolved), Reverse(r.metrics.tasks)));
    let all_idxs: Vec<usize> = (0..tasks.len()).collect();
    let (ov, cnt) = (compute_metrics(&tasks, &all_idxs), compute_evidence(&tasks, &all_idxs, &tu));
    let acc = cnt.accepted_units;
    let tokens_per_objective = ov.tokens.filter(|_| ov.tokens_per_accept.is_some() && acc > 0).map(|tot| div_round_u64(u128::from(tot), u128::from(acc)));
    let pending = attempts.iter().filter(|a| a.state != AttemptState::Reviewed)
        .map(|a| PendingItem { task: a.task.clone(), receipt: a.submission.unwrap_or(a.attempt).get(), state: a.state.as_str().to_string() }).collect();
    ScorecardReport {
        through: last_seq(events), policy: POLICY, work: ov, evidence: cnt,
        recovery: recovery_costs(&tasks, &tu), objectives: cnt.units, accepted_objectives: acc,
        tokens_per_objective, priority, pending,
    }
}

fn compute_metrics(groups: &[Vec<Attempt>], indices: &[usize]) -> WorkMetrics {
    let (mut attempts, mut starts, mut first_pass, mut critical, mut reopened) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut acc, mut pending, mut env, mut measured, mut total_tokens, mut retry_tokens, mut retry_measured) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, false);
    let mut timed = Vec::with_capacity(indices.len());
    for h in indices.iter().filter_map(|&i| groups.get(i)) {
        attempts = attempts.saturating_add(to_u64(h.len()));
        inc(&mut acc, h.last().is_some_and(accepted));
        if let Some(s) = first_scored(h) { starts = starts.saturating_add(1); inc(&mut first_pass, accepted(s)); }
        let (mut h_ms, mut h_timed) = (0u64, !h.is_empty());
        for a in h {
            inc(&mut critical, a.critical); inc(&mut reopened, a.reopened);
            inc(&mut pending, a.state != AttemptState::Reviewed); inc(&mut env, a.verdict == Some(Verdict::Environment));
            if let Some(t) = a.tokens {
                measured = measured.saturating_add(1);
                total_tokens = total_tokens.saturating_add(t.get());
                if a.stage == Stage::Retry { retry_measured = true; retry_tokens = retry_tokens.saturating_add(t.get()); }
            }
            match a.duration { Some(d) => h_ms = h_ms.saturating_add(d.get()), None => h_timed = false }
        }
        if h_timed { timed.push(Some(h_ms)); }
    }
    let (dist, tasks) = (distribution(&timed), to_u64(indices.len()));
    WorkMetrics {
        tasks, attempts, starts, first_pass, critical, reopened, accepted: acc, pending,
        unresolved: tasks.saturating_sub(acc), environment: env, measured,
        tokens: (measured > 0).then_some(total_tokens), retry_tokens: retry_measured.then_some(retry_tokens),
        tokens_per_accept: (measured > 0 && measured == attempts && pending == 0 && acc > 0).then(|| div_round_u64(u128::from(total_tokens), u128::from(acc))),
        timed: dist.measured, median_ms: dist.median, estimated_pass: (starts > 0).then(|| laplace_fixed3(first_pass, starts)),
    }
}

fn compute_evidence(groups: &[Vec<Attempt>], indices: &[usize], units: &[Vec<usize>]) -> EvidenceCounts {
    let (grouped_starts, grouped_passes, accepted_units) = unit_rollup(groups, units);
    let (mut unlinked_tasks, mut source_groups): (u64, BTreeSet<&str>) = (0, BTreeSet::new());
    for f in indices.iter().filter_map(|&i| groups.get(i)?.first()) {
        inc(&mut unlinked_tasks, !is_known(f.objective.as_deref()) && !is_known(f.input_digest.as_deref()));
        if let Some(sg) = f.source_group.as_deref().filter(|s| is_known(Some(s))) { source_groups.insert(sg); }
    }
    let units_len = to_u64(units.len());
    EvidenceCounts {
        units: units_len, grouped_starts, grouped_passes, accepted_units,
        linked_tasks: to_u64(indices.len()).saturating_sub(units_len), unlinked_tasks, source_groups: to_u64(source_groups.len()),
    }
}

fn neighbor_weight_milli(q: &Attempt, c: &Attempt) -> u64 {
    if q.family != c.family || q.complexity == 0 || c.complexity == 0 || q.difficulty == 0 || c.difficulty == 0 { return 0; }
    let (dc, dd) = (q.complexity.abs_diff(c.complexity), q.difficulty.abs_diff(c.difficulty));
    if dc > 1 || dd > 1 { return 0; }
    let (w, mut q_fields, mut common) = ((1_000u64 >> usize::from(dc)) >> usize::from(dd), 3u64, 3u64);
    fn k(s: &str) -> Option<&str> { is_known(Some(s)).then_some(s) }
    for (qv, cv) in [
        (q.operation.as_deref().filter(|s| is_known(Some(s))), c.operation.as_deref().filter(|s| is_known(Some(s)))),
        (k(q.role.as_str()), k(c.role.as_str())), (k(q.sources.as_str()), k(c.sources.as_str())),
        (k(q.risk.as_str()), k(c.risk.as_str())), (k(q.profile.as_str()), k(c.profile.as_str())),
    ] {
        if let Some(qs) = qv {
            q_fields = q_fields.saturating_add(1);
            if let Some(cs) = cv { if qs != cs { return 0; } common = common.saturating_add(1); }
        }
    }
    w.saturating_mul(common) / q_fields
}

fn neighbor_rank(train: &[Vec<Attempt>], tu: &[Vec<usize>], unf: &BTreeSet<EventSeq>, task_to_unit: &[usize], sample: &Attempt, now_secs: i64) -> Option<(String, String, u32)> {
    if sample.risk == Risk::High { return None; }
    let mut groups: BTreeMap<(&str, &str), Vec<usize>> = BTreeMap::new();
    for &idx in tu.iter().flatten() {
        let Some(h) = train.get(idx) else { continue; };
        let (Some(first), Some(s)) = (h.first(), first_scored(h)) else { continue; };
        if unf.contains(&first.attempt) || !is_known(Some(&s.model)) || !is_known(Some(&s.effort)) { continue; }
        if now_secs > 0 && within_age(s.resolved_at_epoch.or(s.reviewed_epoch), now_secs, MAX_AGE_SECS) != Some(true) { continue; }
        if h.iter().all(|a| a.tokens.is_some() && a.state == AttemptState::Reviewed && !a.critical && !a.reopened) {
            groups.entry((s.model.as_str(), s.effort.as_str())).or_default().push(idx);
        }
    }
    let mut best: Option<(u64, &str, &str, u32)> = None;
    for ((model, effort), idxs) in groups {
        let units = whole_units_indexed(&idxs.into_iter().collect(), tu, task_to_unit);
        if units.is_empty() { continue; }
        let (mut mass, mut rate_sum, mut w_rate, mut spend, mut wins) = (0u64, 0u64, 0u128, 0u128, 0u128);
        for u in &units {
            let rate = u.iter().all(|&i| train.get(i).and_then(|h| first_scored(h)).is_some_and(accepted));
            inc(&mut rate_sum, rate);
            let w = u.iter().filter_map(|&i| train.get(i).and_then(|h| first_scored(h).or_else(|| h.first())).map(|c| neighbor_weight_milli(sample, c))).min().unwrap_or(0);
            mass = mass.saturating_add(w);
            if rate { w_rate = w_rate.saturating_add(u128::from(w)); }
            let u_tok: u128 = u.iter().filter_map(|&i| train.get(i)).flat_map(|h| h.iter()).map(|a| u128::from(a.tokens.map_or(0, |t| t.get()))).sum();
            spend = spend.saturating_add(u128::from(w).saturating_mul(u_tok));
            if u.iter().all(|&i| train.get(i).and_then(|h| h.last()).is_some_and(accepted)) { wins = wins.saturating_add(u128::from(w)); }
        }
        if mass < MIN_NEIGHBOR_MASS_MILLI || wins == 0 { continue; }
        let prior_milli = u128::from(rate_sum.saturating_add(1)).saturating_mul(1_000) / u128::from(to_u64(units.len()).saturating_add(2));
        let qual_milli = w_rate.saturating_add(prior_milli.saturating_mul(2)).saturating_mul(1_000) / u128::from(mass.saturating_add(2_000));
        if qual_milli * 10 < u128::from(MIN_PASS_BPS) { continue; }
        let cand = (div_round_u64(spend, wins), model, effort, u32::try_from(qual_milli).unwrap_or(u32::MAX));
        if best.is_none_or(|cur| cand.0 < cur.0) { best = Some(cand); }
    }
    best.map(|(_, m, e, q)| (m.to_owned(), e.to_owned(), q))
}

fn score_pick(history: &[Attempt], pred_milli: u32) -> (bool, u64, u64) {
    let tokens = history.iter().fold(0u64, |acc, a| acc.saturating_add(a.tokens.map_or(0, |t| t.get())));
    let diff = i128::from(pred_milli) - if first_scored(history).is_some_and(accepted) { 1_000 } else { 0 };
    (history.last().is_some_and(accepted), tokens, u64::try_from(diff.saturating_mul(diff)).unwrap_or(u64::MAX))
}

fn aggregate_ranker_score(rows: &[(bool, u64, u64)]) -> Option<RankerScore> {
    if rows.is_empty() { return None; }
    let (n, acc) = (to_u64(rows.len()), to_u64(rows.iter().filter(|r| r.0).count()));
    let (tok_sum, brier_sum) = rows.iter().fold((0u128, 0u128), |(t, b), r| (t.saturating_add(u128::from(r.1)), b.saturating_add(u128::from(r.2))));
    Some(RankerScore {
        objectives: n, accepted: acc, brier_micro: Some(div_round_u64(brier_sum, u128::from(n))),
        tokens_per_accept: (acc > 0).then(|| div_round_u64(tok_sum, u128::from(acc))),
    })
}

fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() { return true; }
    if !needle_lower.is_ascii() { return haystack.to_lowercase().contains(needle_lower); }
    let (hb, nb) = (haystack.as_bytes(), needle_lower.as_bytes());
    nb.len() <= hb.len() && hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

fn attempt_matches_query(a: &Attempt, q_lower: &str) -> bool {
    [
        a.task.as_str(), a.family.as_str(), a.operation.as_deref().unwrap_or(""), a.model.as_str(),
        a.effort.as_str(), a.profile.as_str(), a.objective.as_deref().unwrap_or(""), a.source_group.as_deref().unwrap_or(""),
        a.worker.as_deref().unwrap_or(""), a.reviewer.as_deref().unwrap_or(""),
        a.verdict.map_or("", Verdict::as_str), a.state.as_str(), a.cohort.as_str(), a.stage.as_str(),
    ].into_iter().any(|f| contains_ascii_ci(f, q_lower)) || a.tags.iter().any(|t| contains_ascii_ci(t, q_lower))
}

fn sum_all_tokens(history: &[Attempt]) -> Option<u64> { history.iter().try_fold(0u64, |sum, a| sum.checked_add(a.tokens?.get())) }
fn sum_field(rows: &[&Attempt], f: impl Fn(&Attempt) -> Option<u64>) -> (u64, u64) {
    rows.iter().fold((0u64, 0u64), |(c, s), &a| f(a).map_or((c, s), |v| (c.saturating_add(1), s.saturating_add(v))))
}
fn ratio_bps(num: u64, den: u64) -> u32 {
    if den == 0 { return 0; }
    u32::try_from(div_round_u64(u128::from(num).saturating_mul(10_000), u128::from(den)).min(10_000)).unwrap_or(10_000)
}
fn format_u64_commas(val: u64) -> String {
    let s = val.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) { out.push(','); }
        out.push(char::from(b));
    }
    out
}
fn take_indices<T>(items: Vec<T>, keep_indices: &[usize]) -> Vec<T> {
    let keep: BTreeSet<usize> = keep_indices.iter().copied().collect();
    items.into_iter().enumerate().filter_map(|(i, v)| keep.contains(&i).then_some(v)).collect()
}
fn cap_items<T>(items: Vec<T>, details: bool) -> (Vec<T>, u64) {
    let total = items.len();
    let keep = if details { total } else { total.min(3) };
    (items.into_iter().take(keep).collect(), to_u64(total.saturating_sub(keep)))
}
fn inc(c: &mut u64, cond: bool) { if cond { *c = c.saturating_add(1); } }
fn bump(map: &mut BTreeMap<String, u64>, key: &str) { *map.entry(key.to_owned()).or_insert(0) += 1; }
fn last_seq(events: &[EventRecord]) -> i64 { events.last().map_or(0, |e| e.seq.get()) }
fn to_u64(n: usize) -> u64 { u64::try_from(n).unwrap_or(u64::MAX) }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::longhorizen_core::types::EventSeq;
    use serde_json::json;

    fn mk_event(
        seq: i64,
        task: &str,
        kind: &str,
        actor: &str,
        iso: &str,
        data: serde_json::Value,
    ) -> Result<EventRecord, CoreError> {
        Ok(EventRecord {
            seq: EventSeq::new(seq)?,
            project: "proj".to_string(),
            task: task.to_string(),
            kind: kind.to_string(),
            actor: actor.to_string(),
            received_iso: iso.to_string(),
            request: format!("req-{seq}"),
            data,
        })
    }

    #[test]
    fn distribution_median_and_p95_threshold() {
        let small: Vec<Option<u64>> = (1..=10).map(Some).collect();
        let ds = distribution(&small);
        assert_eq!(ds.measured, 10);
        assert_eq!(ds.median, Some(6));
        assert_eq!(ds.p95, None);

        let large: Vec<Option<u64>> = (1..=20).map(Some).collect();
        let dl = distribution(&large);
        assert_eq!(dl.measured, 20);
        assert_eq!(dl.p95, Some(19));
    }

    #[test]
    fn lookup_brief_packet_and_inbox_flow() -> Result<(), CoreError> {
        let events = vec![
            mk_event(
                1,
                "t1",
                "start",
                "w1",
                "2026-12-01T00:00:00Z",
                json!({
                    "family": "build", "operation": "transform", "complexity": 2, "difficulty": 2,
                    "role": "standalone", "sources": "single", "risk": "low", "profile": "provider-defaults",
                    "model": "gpt-6.3-astra", "effort": "medium", "objective": "o1", "source_group": "g1",
                    "input_digest": "a".repeat(64), "tags": ["holdout"]
                }),
            )?,
            mk_event(
                2,
                "t1",
                "submit",
                "w1",
                "2026-12-01T00:01:00Z",
                json!({
                    "ref": 1, "tokens": 12000, "fresh": 3000, "seconds": 15
                }),
            )?,
            mk_event(
                3,
                "t1",
                "review",
                "r1",
                "2026-12-01T00:02:00Z",
                json!({
                    "ref": 1, "verdict": "pass", "critical": false
                }),
            )?,
        ];

        let worker_view = lookup(&events, &LookupFilters::default(), true)?;
        assert_eq!(worker_view.matches, 0);
        assert_eq!(worker_view.evidence, "unknown");

        let full_view = lookup(
            &events,
            &LookupFilters {
                family: Some("build".to_string()),
                ..Default::default()
            },
            false,
        )?;
        assert_eq!(full_view.matches, 1);
        assert!(format_brief("proj", &full_view).contains("12,000"));
        assert!(format_packet("proj", &full_view, "build", 2, 2).contains("1/1"));

        let inbox = inbox_summary(&events, 1)?;
        assert_eq!(inbox.through, 3);
        assert_eq!(inbox.changes.get("review").copied(), Some(1));
        assert!(inbox_summary(&events, 99).is_err());
        Ok(())
    }

    #[test]
    fn scorecard_prioritize_outcomes_and_weekly() -> Result<(), CoreError> {
        let events = vec![
            mk_event(
                1,
                "t1",
                "start",
                "w1",
                "2026-12-10T00:00:00Z",
                json!({
                    "family": "build", "operation": "transform", "complexity": 2, "difficulty": 2,
                    "role": "standalone", "sources": "single", "risk": "low", "profile": "provider-defaults",
                    "model": "gpt-6.3-astra", "effort": "medium", "objective": "o1", "source_group": "g1",
                    "input_digest": "b".repeat(64)
                }),
            )?,
            mk_event(
                2,
                "t1",
                "submit",
                "w1",
                "2026-12-10T00:01:00Z",
                json!({
                    "ref": 1, "tokens": 20000, "fresh": 4000, "seconds": 30
                }),
            )?,
            mk_event(
                3,
                "t1",
                "review",
                "r1",
                "2026-12-10T00:02:00Z",
                json!({
                    "ref": 1, "verdict": "fail", "critical": false
                }),
            )?,
        ];

        let sc = scorecard_report(&events)?;
        assert_eq!(sc.objectives, 1);
        assert_eq!(sc.accepted_objectives, 0);

        let pri = prioritize(&sc, 100_000);
        assert_eq!(pri.priorities.len(), 1);
        assert_eq!(pri.priorities[0].reason, "gather labels");
        assert!(pri.priorities[0].within_plan);

        let out = outcomes_summary(&events)?;
        assert_eq!(out.unresolved, 1);
        assert_eq!(out.first_pass_bps, Some(0));

        let until = crate::longhorizen_core::ledger::parse_rfc3339_epoch_secs("2026-12-12T00:00:00Z").unwrap_or(0);
        let wk = weekly_report(&events, until, false, Some(100_000))?;
        assert_eq!(wk.misses, 1);
        assert_eq!(wk.measured_miss_tokens, Some(20_000));
        Ok(())
    }

    #[test]
    fn archive_rankers_rejects_duplicate_tier() -> Result<(), CoreError> {
        let events = vec![
            mk_event(
                1,
                "c1",
                "import",
                "sys",
                "2026-12-01T00:00:00Z",
                json!({
                    "cohort": "matched", "family": "build", "complexity": 2, "difficulty": 2,
                    "model": "m1", "effort": "high", "input_digest": "c".repeat(64), "verdict": "pass", "tokens": 1000
                }),
            )?,
            mk_event(
                2,
                "c2",
                "import",
                "sys",
                "2026-12-01T00:00:00Z",
                json!({
                    "cohort": "matched", "family": "build", "complexity": 2, "difficulty": 2,
                    "model": "m1", "effort": "high", "input_digest": "c".repeat(64), "verdict": "fail", "tokens": 2000
                }),
            )?,
        ];
        assert!(archive_rankers(&events).is_err());
        Ok(())
    }
}
