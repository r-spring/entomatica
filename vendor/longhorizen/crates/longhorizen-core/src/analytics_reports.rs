//! Pure zero-I/O reporting, lookup, scorecard, prioritization, ranker comparison, and weekly reports.
//!
//! Mirrors the read-only reporting surface of `hub.py` (lines 250-450) and `analytics.py`
//! using exact integer and fixed-decimal arithmetic (zero floating-point operations).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize, Serializer};

use crate::analytics::{
    RecommendQuery, RecommendResult, RecoveryStats, laplace_fixed3, recommend, recovery_costs,
    within_age,
};
use crate::error::CoreError;
use crate::grouping::{linked_units, separate, unfinished_siblings, whole_groups};
use crate::ledger::{
    Attempt, EventRecord, accepted, first_scored, is_holdout, pending_live, project_attempts,
};
use crate::types::{
    AttemptState, Cohort, FixedDecimal3, MAX_AGE_SECS, MIN_PASS_BPS, MIN_STARTS, POLICY, Risk,
    Stage, Verdict,
};

const WEEK_SECS: i64 = 7 * 86_400;
const MIN_NEIGHBOR_MASS_MILLI: u64 = 3_000;
const DEFAULT_PAIRED_BASE_TOKENS: u64 = 18_000;

fn serialize_opt_fixed3<S: Serializer>(
    value: &Option<FixedDecimal3>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(v) => serializer.serialize_str(&v.to_decimal_string()),
        None => serializer.serialize_none(),
    }
}

fn serialize_attempts<S: Serializer>(
    attempts: &[Attempt],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct AttemptView<'a> {
        attempt: i64,
        task: &'a str,
        cohort: &'static str,
        stage: &'static str,
        state: &'static str,
        family: &'a str,
        operation: Option<&'a str>,
        complexity: u8,
        difficulty: u8,
        role: &'static str,
        sources: &'static str,
        risk: &'static str,
        profile: &'a str,
        model: &'a str,
        effort: &'a str,
        objective: Option<&'a str>,
        input_digest: Option<&'a str>,
        source_group: Option<&'a str>,
        tags: &'a [String],
        worker: Option<&'a str>,
        reviewer: Option<&'a str>,
        verdict: Option<&'static str>,
        tokens: Option<u64>,
        fresh: Option<u64>,
        duration_ms: Option<u64>,
        critical: bool,
        reopened: bool,
        is_call: bool,
        has_series: bool,
        resolved_at_epoch: Option<i64>,
        reviewed_epoch: Option<i64>,
        submission: Option<i64>,
        review: Option<i64>,
    }
    let views: Vec<AttemptView<'_>> = attempts
        .iter()
        .map(|a| AttemptView {
            attempt: a.attempt.get(),
            task: a.task.as_str(),
            cohort: a.cohort.as_str(),
            stage: a.stage.as_str(),
            state: a.state.as_str(),
            family: a.family.as_str(),
            operation: a.operation.as_deref(),
            complexity: a.complexity,
            difficulty: a.difficulty,
            role: a.role.as_str(),
            sources: a.sources.as_str(),
            risk: a.risk.as_str(),
            profile: a.profile.as_str(),
            model: a.model.as_str(),
            effort: a.effort.as_str(),
            objective: a.objective.as_deref(),
            input_digest: a.input_digest.as_deref(),
            source_group: a.source_group.as_deref(),
            tags: &a.tags,
            worker: a.worker.as_deref(),
            reviewer: a.reviewer.as_deref(),
            verdict: a.verdict.map(Verdict::as_str),
            tokens: a.tokens.map(|t| t.get()),
            fresh: a.fresh.map(|t| t.get()),
            duration_ms: a.duration.map(|d| d.get()),
            critical: a.critical,
            reopened: a.reopened,
            is_call: a.is_call,
            has_series: a.has_series,
            resolved_at_epoch: a.resolved_at_epoch,
            reviewed_epoch: a.reviewed_epoch,
            submission: a.submission.map(|s| s.get()),
            review: a.review.map(|r| r.get()),
        })
        .collect();
    views.serialize(serializer)
}

/// Exact integer distribution summary (median and p95 for `measured >= 20`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Distribution {
    /// Count of non-missing observations.
    pub measured: u64,
    /// Total eligible records considered.
    pub eligible: u64,
    /// Exact integer median (half-up rounded for even sample counts).
    pub median: Option<u64>,
    /// Upper-tail 95th percentile when `measured >= 20`.
    pub p95: Option<u64>,
}

/// Computes an integer [`Distribution`] over optional `u64` observations.
pub fn distribution(values: &[Option<u64>]) -> Distribution {
    let mut obs: Vec<u64> = values.iter().filter_map(|v| *v).collect();
    obs.sort_unstable();
    let measured = obs.len();
    let median = if measured == 0 {
        None
    } else if measured % 2 == 1 {
        obs.get(measured / 2).copied()
    } else {
        let a = u128::from(obs[measured / 2 - 1]);
        let b = u128::from(obs[measured / 2]);
        u64::try_from((a.saturating_add(b).saturating_add(1)) / 2).ok()
    };
    let p95 = if measured >= 20 {
        let idx = (measured.saturating_mul(95))
            .div_ceil(100)
            .saturating_sub(1);
        obs.get(idx).copied()
    } else {
        None
    };
    Distribution {
        measured: u64::try_from(measured).unwrap_or(u64::MAX),
        eligible: u64::try_from(values.len()).unwrap_or(u64::MAX),
        median,
        p95,
    }
}

/// Filter criteria for [`lookup`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupFilters {
    /// Optional operation label.
    pub operation: Option<String>,
    /// Optional family label.
    pub family: Option<String>,
    /// Optional complexity score (`1..=5`).
    pub complexity: Option<u8>,
    /// Optional difficulty score (`1..=5`).
    pub difficulty: Option<u8>,
    /// Optional attempt stage label.
    pub stage: Option<String>,
    /// Optional cohort label.
    pub cohort: Option<String>,
    /// Required tags (all must be present).
    pub tags: Vec<String>,
    /// Optional case-insensitive substring query.
    pub query: Option<String>,
}

/// Aggregated summary row grouped by `(cohort, family, complexity, difficulty, stage, model, effort)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryRow {
    /// Cohort label.
    pub cohort: String,
    /// Family label.
    pub family: String,
    /// Complexity score.
    pub complexity: u8,
    /// Difficulty score.
    pub difficulty: u8,
    /// Stage label.
    pub stage: String,
    /// Model identifier.
    pub model: String,
    /// Effort identifier.
    pub effort: String,
    /// Accepted pass count.
    pub passed: u64,
    /// Scored attempt count (excludes `environment` and pending).
    pub scored: u64,
    /// Outcome/state histogram.
    pub outcomes: BTreeMap<String, u64>,
    /// Count of token-measured attempts.
    pub measured: u64,
    /// Total tokens across measured attempts, when any exist.
    pub total_tokens: Option<u64>,
    /// Count of duration-measured attempts.
    pub timed: u64,
    /// Total duration in milliseconds across timed attempts, when any exist.
    pub total_ms: Option<u64>,
}

/// Output of [`lookup`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LookupResult {
    /// Latest ledger sequence included.
    pub through: i64,
    /// Matching attempt count.
    pub matches: u64,
    /// Evidence status (`"observations only"` or `"unknown"`).
    pub evidence: &'static str,
    /// Grouped summary rows.
    pub summary: Vec<SummaryRow>,
    /// Matching projected attempts.
    #[serde(serialize_with = "serialize_attempts")]
    pub attempts: Vec<Attempt>,
}

/// Groups projected attempts matching `hub.py:summarize`.
pub fn summarize(attempts: &[Attempt]) -> Vec<SummaryRow> {
    type Key = (String, String, u8, u8, String, String, String);
    let mut groups: BTreeMap<Key, Vec<&Attempt>> = BTreeMap::new();
    for a in attempts {
        let key = (
            a.cohort.as_str().to_string(),
            a.family.clone(),
            a.complexity,
            a.difficulty,
            a.stage.as_str().to_string(),
            a.model.clone(),
            a.effort.clone(),
        );
        groups.entry(key).or_default().push(a);
    }
    let mut out = Vec::with_capacity(groups.len());
    for ((cohort, family, complexity, difficulty, stage, model, effort), rows) in groups {
        let mut outcomes: BTreeMap<String, u64> = BTreeMap::new();
        let mut passed = 0u64;
        let mut scored = 0u64;
        let mut measured = 0u64;
        let mut total_tokens = 0u64;
        let mut timed = 0u64;
        let mut total_ms = 0u64;
        for a in rows {
            let label = match a.verdict {
                Some(v) => v.as_str().to_string(),
                None => a.state.as_str().to_string(),
            };
            *outcomes.entry(label).or_insert(0) += 1;
            if accepted(a) {
                passed = passed.saturating_add(1);
            }
            if matches!(a.verdict, Some(v) if v.is_scored()) {
                scored = scored.saturating_add(1);
            }
            if let Some(t) = a.tokens {
                measured = measured.saturating_add(1);
                total_tokens = total_tokens.saturating_add(t.get());
            }
            if let Some(d) = a.duration {
                timed = timed.saturating_add(1);
                total_ms = total_ms.saturating_add(d.get());
            }
        }
        out.push(SummaryRow {
            cohort,
            family,
            complexity,
            difficulty,
            stage,
            model,
            effort,
            passed,
            scored,
            outcomes,
            measured,
            total_tokens: (measured > 0).then_some(total_tokens),
            timed,
            total_ms: (timed > 0).then_some(total_ms),
        });
    }
    out
}

/// Filters projected events according to [`LookupFilters`], matching `hub.py:lookup`.
pub fn lookup(
    events: &[EventRecord],
    filters: &LookupFilters,
    worker: bool,
) -> Result<LookupResult, CoreError> {
    let attempts = project_attempts(events)?;
    let query_cf = filters.query.as_deref().map(str::to_lowercase);
    let mut found = Vec::new();
    for a in attempts {
        if worker && is_holdout(&a) {
            continue;
        }
        if filters
            .operation
            .as_deref()
            .is_some_and(|op| a.operation.as_deref() != Some(op))
            || filters.family.as_deref().is_some_and(|f| a.family != f)
            || filters.complexity.is_some_and(|c| a.complexity != c)
            || filters.difficulty.is_some_and(|d| a.difficulty != d)
            || filters
                .stage
                .as_deref()
                .is_some_and(|s| a.stage.as_str() != s)
            || filters
                .cohort
                .as_deref()
                .is_some_and(|c| a.cohort.as_str() != c)
            || !filters.tags.iter().all(|t| a.tags.iter().any(|x| x == t))
        {
            continue;
        }
        if let Some(q) = query_cf.as_deref()
            && !attempt_matches_query(&a, q)
        {
            continue;
        }
        found.push(a);
    }
    let summary = summarize(&found);
    let through = events.last().map_or(0, |e| e.seq.get());
    let matches = u64::try_from(found.len()).unwrap_or(u64::MAX);
    Ok(LookupResult {
        through,
        matches,
        evidence: if found.is_empty() {
            "unknown"
        } else {
            "observations only"
        },
        summary,
        attempts: found,
    })
}

/// Formats a compact human-readable brief matching `hub.py:brief`.
pub fn format_brief(project: &str, result: &LookupResult) -> String {
    let header = format!(
        "{project} | {} attempts | through receipt {}",
        result.matches, result.through
    );
    if result.matches == 0 {
        return format!("{header}\nNo matching evidence. Performance unknown.");
    }
    let mut lines = vec![
        header,
        "Cohort     Family       C/D  Stage        Model + effort               Pass   Tokens (coverage)".to_string(),
    ];
    for r in &result.summary {
        let total_rows: u64 = r.outcomes.values().sum();
        let sc = format!("{}/{}", r.complexity, r.difficulty);
        let wk = format!("{} {}", r.model, r.effort);
        let ps = if r.scored > 0 {
            format!("{}/{}", r.passed, r.scored)
        } else {
            "-".to_string()
        };
        let tk = match r.total_tokens {
            Some(t) if r.measured > 0 => format_u64_commas(t),
            _ => "?".to_string(),
        };
        lines.push(format!(
            "{:<10} {:<12} {:<4} {:<12} {:<28} {:<6} {tk} ({}/{total_rows})",
            r.cohort, r.family, sc, r.stage, wk, ps, r.measured
        ));
    }
    lines.push(
        "Pass counts exclude pending and environment. Tokens include measured misses.".to_string(),
    );
    for a in &result.attempts {
        if matches!(a.cohort, Cohort::Live | Cohort::Research) {
            let latest = a.review.or(a.submission).unwrap_or(a.attempt).get();
            let outcome = match a.verdict {
                Some(v) => v.as_str(),
                None => a.state.as_str(),
            };
            lines.push(format!(
                "\n{} | attempt {} | {outcome} (receipt {latest})",
                a.task,
                a.attempt.get()
            ));
        }
    }
    lines.join("\n")
}

/// Formats a compact routing packet matching `hub.py:packet`.
pub fn format_packet(
    project: &str,
    result: &LookupResult,
    family: &str,
    complexity: u8,
    difficulty: u8,
) -> String {
    let hdr = format!(
        "{project} {family} {complexity}/{difficulty} through {} | {} attempts",
        result.through, result.matches
    );
    if result.matches == 0 {
        return format!("{hdr} | unknown");
    }
    let mut lines = vec![
        hdr,
        "cohort stage model effort pass/scored tokens(coverage) seconds(coverage)".to_string(),
    ];
    for r in &result.summary {
        let n: u64 = r.outcomes.values().sum();
        let ps = if r.scored > 0 {
            format!("{}/{}", r.passed, r.scored)
        } else {
            "?".to_string()
        };
        let tk = match r.total_tokens {
            Some(t) if r.measured > 0 => format!("{t}({}/{n})", r.measured),
            _ => "?".to_string(),
        };
        let sec = match r.total_ms {
            Some(ms) if r.timed > 0 => {
                let s = ms / 1_000;
                format!("{s}({}/{n})", r.timed)
            }
            _ => "?".to_string(),
        };
        lines.push(format!(
            "{} {} {} {} {ps} {tk} {sec}",
            r.cohort, r.stage, r.model, r.effort
        ));
    }
    lines
        .push("Unknown = ?. Costs include measured misses. Retries may have feedback.".to_string());
    lines.join("\n")
}

/// Lane workload counts for [`InboxSummary`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneCounts {
    /// Active working tasks.
    pub working: u64,
    /// Submitted tasks awaiting review.
    pub pending: u64,
    /// Reviewed tasks that are not accepted.
    pub unresolved: u64,
}

/// Pure inbox status summary matching `hub.py:inbox` and `pending_live`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxSummary {
    /// Latest sequence included.
    pub through: i64,
    /// Cutoff sequence requested.
    pub after: i64,
    /// Event-kind counts after `after`.
    pub changes: BTreeMap<String, u64>,
    /// Evidence status (`"recorded"` or `"unknown"`).
    pub evidence: &'static str,
    /// Live unpaired lane counts.
    pub live: LaneCounts,
    /// Compact research lane counts.
    pub research: LaneCounts,
    /// Paired evaluation lane counts.
    pub paired: LaneCounts,
    /// Count of unpaired live pending submissions.
    pub pending_live_count: u64,
}

/// Computes an [`InboxSummary`] from the event log, matching `hub.py:inbox`.
pub fn inbox_summary(events: &[EventRecord], after: i64) -> Result<InboxSummary, CoreError> {
    if after != 0 && !events.iter().any(|e| e.seq.get() == after) {
        return Err(CoreError::InvalidState(
            "Use a prior receipt in this project at or before the selected cutoff".to_string(),
        ));
    }
    let attempts = project_attempts(events)?;
    let mut latest: BTreeMap<&str, &Attempt> = BTreeMap::new();
    let mut paired_tasks: BTreeSet<&str> = BTreeSet::new();
    for a in &attempts {
        if matches!(a.cohort, Cohort::Live | Cohort::Research) {
            latest.insert(a.task.as_str(), a);
            if a.has_series {
                paired_tasks.insert(a.task.as_str());
            }
        }
    }
    let mut live = LaneCounts::default();
    let mut research = LaneCounts::default();
    let mut paired = LaneCounts::default();
    for (&task, &a) in &latest {
        let lane = if paired_tasks.contains(task) {
            &mut paired
        } else if a.cohort == Cohort::Research {
            &mut research
        } else {
            &mut live
        };
        match a.state {
            AttemptState::Working => lane.working = lane.working.saturating_add(1),
            AttemptState::Pending => lane.pending = lane.pending.saturating_add(1),
            AttemptState::Reviewed => {
                if !accepted(a) {
                    lane.unresolved = lane.unresolved.saturating_add(1);
                }
            }
        }
    }
    let mut changes: BTreeMap<String, u64> = BTreeMap::new();
    for ev in events {
        if ev.seq.get() > after {
            *changes.entry(ev.kind.clone()).or_insert(0) += 1;
        }
    }
    let pend_live = u64::try_from(pending_live(&attempts).len()).unwrap_or(u64::MAX);
    Ok(InboxSummary {
        through: events.last().map_or(0, |e| e.seq.get()),
        after,
        changes,
        evidence: if events.is_empty() {
            "unknown"
        } else {
            "recorded"
        },
        live,
        research,
        paired,
        pending_live_count: pend_live,
    })
}

/// Independent evidence counts matching `analytics.py:evidence_counts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceCounts {
    /// Total linked task units.
    pub units: u64,
    /// Units where every member has a scored first attempt.
    pub grouped_starts: u64,
    /// Scored units where every first attempt passed.
    pub grouped_passes: u64,
    /// Units where every member ended accepted.
    pub accepted_units: u64,
    /// Extra tasks merged into existing units.
    pub linked_tasks: u64,
    /// Tasks lacking known `objective` and `input_digest`.
    pub unlinked_tasks: u64,
    /// Distinct known source groups.
    pub source_groups: u64,
}

/// Aggregate work metrics matching `analytics.py:metrics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkMetrics {
    /// Total task histories.
    pub tasks: u64,
    /// Total attempts.
    pub attempts: u64,
    /// Tasks with a scored first attempt.
    pub starts: u64,
    /// Scored first attempts accepted.
    pub first_pass: u64,
    /// Attempts flagged critical.
    pub critical: u64,
    /// Attempts flagged reopened.
    pub reopened: u64,
    /// Tasks ending accepted.
    pub accepted: u64,
    /// Unreviewed attempts.
    pub pending: u64,
    /// Tasks not ending accepted.
    pub unresolved: u64,
    /// Attempts with verdict `environment`.
    pub environment: u64,
    /// Token-measured attempts.
    pub measured: u64,
    /// Total tokens across measured attempts, if any.
    pub tokens: Option<u64>,
    /// Total retry-stage tokens across measured attempts, if any.
    pub retry_tokens: Option<u64>,
    /// Tokens per accepted task when all attempts are measured and reviewed.
    pub tokens_per_accept: Option<u64>,
    /// Tasks with complete duration measurements.
    pub timed: u64,
    /// Median task duration in milliseconds.
    pub median_ms: Option<u64>,
    /// Laplace pass estimate (`(first_pass + 1) / (starts + 2)`).
    #[serde(serialize_with = "serialize_opt_fixed3")]
    pub estimated_pass: Option<FixedDecimal3>,
}

/// Per-class priority row inside [`ScorecardReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClassPriorityRow {
    /// Family label.
    pub family: String,
    /// Complexity score.
    pub complexity: u8,
    /// Difficulty score.
    pub difficulty: u8,
    /// Operation label (`"unknown"` when unset).
    pub operation: String,
    /// Role label.
    pub role: String,
    /// Sources label.
    pub sources: String,
    /// Aggregate metrics for complete linked units in this class.
    pub metrics: WorkMetrics,
    /// Evidence counts for complete linked units in this class.
    pub evidence: EvidenceCounts,
    /// Tasks excluded to preserve whole linked units.
    pub excluded_tasks: u64,
    /// Recovery cost breakdown.
    pub recovery: RecoveryStats,
}

/// Unreviewed attempt item listed in [`ScorecardReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingItem {
    /// Task key.
    pub task: String,
    /// Submission receipt or opening attempt sequence ID.
    pub receipt: i64,
    /// Attempt state label.
    pub state: String,
}

/// Full scorecard matching `analytics.py:report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScorecardReport {
    /// Latest ledger sequence included.
    pub through: i64,
    /// Active routing policy identifier.
    pub policy: &'static str,
    /// Overall work metrics.
    pub work: WorkMetrics,
    /// Overall evidence counts.
    pub evidence: EvidenceCounts,
    /// Overall recovery costs.
    pub recovery: RecoveryStats,
    /// Total linked objectives.
    pub objectives: u64,
    /// Total accepted objectives.
    pub accepted_objectives: u64,
    /// Tokens per accepted objective when complete.
    pub tokens_per_objective: Option<u64>,
    /// Priority-sorted class breakdown.
    pub priority: Vec<ClassPriorityRow>,
    /// Unreviewed items.
    pub pending: Vec<PendingItem>,
}

/// Computes the project scorecard report matching `analytics.py:report`.
pub fn scorecard_report(events: &[EventRecord]) -> Result<ScorecardReport, CoreError> {
    let attempts = project_attempts(events)?;
    Ok(build_scorecard(events, &attempts))
}

/// Query passed to [`suggest_decision`].
#[derive(Debug, Clone, Default)]
pub struct DecisionQuery<'a> {
    /// Task family.
    pub family: &'a str,
    /// Complexity score (`1..=5`).
    pub complexity: u8,
    /// Difficulty score (`1..=5`).
    pub difficulty: u8,
    /// Optional operation label.
    pub operation: Option<&'a str>,
    /// Optional role label.
    pub role: Option<&'a str>,
    /// Optional sources label.
    pub sources: Option<&'a str>,
    /// Optional risk label.
    pub risk: Option<&'a str>,
    /// Optional profile label.
    pub profile: Option<&'a str>,
    /// Optional objective to withhold from training history.
    pub objective: Option<&'a str>,
    /// Optional input digest to withhold from training history.
    pub input_digest: Option<&'a str>,
    /// Optional source group to withhold from training history.
    pub source_group: Option<&'a str>,
    /// Optional remaining token allowance.
    pub remaining_tokens: Option<u64>,
    /// Optional remaining capacity percentage.
    pub capacity: Option<u8>,
}

/// Output of [`suggest_decision`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DecisionResult {
    /// Latest ledger sequence included.
    pub through: i64,
    /// Count of historical tasks excluded to avoid leakage.
    pub related_excluded: u64,
    /// Underlying `shadow-3` recommendation result.
    pub recommendation: RecommendResult,
}

/// Generates a leakage-separated routing suggestion matching `analytics.py:decision`.
pub fn suggest_decision(
    events: &[EventRecord],
    query: &DecisionQuery<'_>,
    now_secs: i64,
) -> Result<DecisionResult, CoreError> {
    let attempts = project_attempts(events)?;
    let histories = collect_histories(&attempts, false);
    let mut w_obj = BTreeSet::new();
    let mut w_dig = BTreeSet::new();
    let mut w_grp = BTreeSet::new();
    if let Some(o) = query.objective.filter(|s| is_known(Some(s))) {
        w_obj.insert(o);
    }
    if let Some(d) = query.input_digest.filter(|s| is_known(Some(s))) {
        w_dig.insert(d);
    }
    if let Some(g) = query.source_group.filter(|s| is_known(Some(s))) {
        w_grp.insert(g);
    }
    let sep_indices = separate(&histories, &w_obj, &w_dig, &w_grp);
    let pop: Vec<Vec<Attempt>> = sep_indices
        .iter()
        .filter_map(|&idx| histories.get(idx).cloned())
        .collect();
    let related_excluded =
        u64::try_from(histories.len().saturating_sub(pop.len())).unwrap_or(u64::MAX);
    let comp_indices: Vec<usize> = pop
        .iter()
        .enumerate()
        .filter_map(|(i, h)| {
            let f = h.first()?;
            (f.family == query.family
                && f.complexity == query.complexity
                && f.difficulty == query.difficulty)
                .then_some(i)
        })
        .collect();
    let rec = recommend(
        &pop,
        &comp_indices,
        &RecommendQuery {
            operation: query.operation,
            role: query.role,
            sources: query.sources,
            risk: query.risk,
            profile: query.profile,
            remaining_tokens: query.remaining_tokens,
            capacity: query.capacity,
        },
        now_secs,
    );
    Ok(DecisionResult {
        through: events.last().map_or(0, |e| e.seq.get()),
        related_excluded,
        recommendation: rec,
    })
}

/// One prioritized class evaluation opportunity matching `analytics.py:prioritize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PriorityOpportunity {
    /// Family label.
    pub family: String,
    /// Complexity score.
    pub complexity: u8,
    /// Difficulty score.
    pub difficulty: u8,
    /// Operation label.
    pub operation: String,
    /// Role label.
    pub role: String,
    /// Sources label.
    pub sources: String,
    /// Independent grouped starts.
    pub starts: u64,
    /// Raw task starts.
    pub task_starts: u64,
    /// First-pass misses (`starts - passes`).
    pub misses: u64,
    /// Measured retry tokens.
    pub measured_retry_tokens: Option<u64>,
    /// Prioritization rationale.
    pub reason: &'static str,
    /// Estimated paired allowance tokens.
    pub paired_allowance: u64,
    /// True if eligible and fits within remaining budget.
    pub within_plan: bool,
}

/// Output of [`prioritize`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrioritizeResult {
    /// Unallocated tokens remaining after eligible allowances.
    pub remaining: u64,
    /// Prioritized opportunities.
    pub priorities: Vec<PriorityOpportunity>,
}

/// Computes prioritized evaluation opportunities matching `analytics.py:prioritize`.
pub fn prioritize(scorecard: &ScorecardReport, mut remaining_tokens: u64) -> PrioritizeResult {
    let mut opps = Vec::new();
    for r in &scorecard.priority {
        let n = r.evidence.grouped_starts;
        if n == 0 {
            continue;
        }
        let wins = r.evidence.grouped_passes;
        let sens_low = u128::from(wins.saturating_add(1)).saturating_mul(10_000)
            < u128::from(n.saturating_add(3)).saturating_mul(u128::from(MIN_PASS_BPS));
        let sens_high = u128::from(wins.saturating_add(2)).saturating_mul(10_000)
            >= u128::from(n.saturating_add(3)).saturating_mul(u128::from(MIN_PASS_BPS));
        let reason = if n < MIN_STARTS {
            "gather labels"
        } else if sens_low && sens_high {
            "quality decision sensitive to one more observation"
        } else if r
            .metrics
            .retry_tokens
            .is_some_and(|rt| rt >= DEFAULT_PAIRED_BASE_TOKENS)
        {
            "compare a cheaper repair or a clearer contract"
        } else {
            "hold until drift or a new error"
        };
        let total_tok = r.metrics.tokens.unwrap_or(0);
        let denom = r.metrics.measured.max(1);
        let mean_tok = (total_tok / denom).max(DEFAULT_PAIRED_BASE_TOKENS);
        // round(2 * mean_tok * (1 + (n - wins + 1) / (n + 2)))
        let miss = n.saturating_sub(wins);
        let num = u128::from(mean_tok)
            .saturating_mul(2)
            .saturating_mul(u128::from(
                n.saturating_mul(2).saturating_add(3).saturating_sub(wins),
            ));
        let den = u128::from(n.saturating_add(2));
        let al = u64::try_from(num.saturating_add(den / 2) / den).unwrap_or(u64::MAX);
        let _ = miss;
        let elig = !reason.starts_with("hold") && al <= remaining_tokens;
        if elig {
            remaining_tokens = remaining_tokens.saturating_sub(al);
        }
        opps.push(PriorityOpportunity {
            family: r.family.clone(),
            complexity: r.complexity,
            difficulty: r.difficulty,
            operation: r.operation.clone(),
            role: r.role.clone(),
            sources: r.sources.clone(),
            starts: n,
            task_starts: r.metrics.starts,
            misses: n.saturating_sub(wins),
            measured_retry_tokens: r.metrics.retry_tokens,
            reason,
            paired_allowance: al,
            within_plan: elig,
        });
    }
    PrioritizeResult {
        remaining: remaining_tokens,
        priorities: opps,
    }
}

/// Pure outcomes summary across linked objectives matching `analytics.py:objectives`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutcomesSummary {
    /// Total linked objectives.
    pub objectives: u64,
    /// Accepted objectives.
    pub accepted: u64,
    /// Total tasks.
    pub tasks: u64,
    /// Total attempts.
    pub attempts: u64,
    /// Pending objectives.
    pub pending: u64,
    /// Scored objectives.
    pub scored: u64,
    /// Objectives accepted on first attempt.
    pub first_pass: u64,
    /// Objectives with any critical flag.
    pub critical: u64,
    /// Objectives with any reopened flag.
    pub reopened: u64,
    /// Objectives not ending accepted.
    pub unresolved: u64,
    /// Objectives missing known `objective` and `input_digest`.
    pub task_fallbacks: u64,
    /// First-pass rate in basis points (`0..=10_000`).
    pub first_pass_bps: Option<u32>,
    /// Acceptance rate in basis points (`0..=10_000`).
    pub acceptance_rate_bps: Option<u32>,
    /// Recovery cost breakdown.
    pub recovery: RecoveryStats,
    /// Duration distribution in milliseconds.
    pub duration_ms: Distribution,
    /// Tokens per accepted objective (when no pending objectives).
    pub tokens_per_accept: Option<u64>,
    /// Fresh tokens per accepted objective (when no pending objectives).
    pub fresh_per_accept: Option<u64>,
    /// Total correction events recorded.
    pub corrections: u64,
}

/// Computes an [`OutcomesSummary`] directly from the event log.
pub fn outcomes_summary(events: &[EventRecord]) -> Result<OutcomesSummary, CoreError> {
    let attempts = project_attempts(events)?;
    let hs = collect_histories(&attempts, false);
    let parents = linked_units(&hs);

    let mut accepted_cnt = 0u64;
    let mut tasks_cnt = 0u64;
    let mut attempts_cnt = 0u64;
    let mut pending_cnt = 0u64;
    let mut scored_cnt = 0u64;
    let mut first_pass_cnt = 0u64;
    let mut critical_cnt = 0u64;
    let mut reopened_cnt = 0u64;
    let mut fallbacks = 0u64;
    let mut dur_vals: Vec<Option<u64>> = Vec::with_capacity(parents.len());
    let mut all_tok_sum = 0u64;
    let mut all_tok_present = true;
    let mut all_fresh_sum = 0u64;
    let mut all_fresh_present = true;

    for u in &parents {
        let mut obj_acc = true;
        let mut obj_pending = false;
        let mut obj_scored = true;
        let mut obj_fp = true;
        let mut obj_crit = false;
        let mut obj_reop = false;
        let mut obj_dur = 0u64;
        let mut obj_dur_ok = true;
        let mut obj_tok = 0u64;
        let mut obj_tok_ok = true;
        let mut obj_fresh = 0u64;
        let mut obj_fresh_ok = true;

        tasks_cnt = tasks_cnt.saturating_add(u64::try_from(u.len()).unwrap_or(u64::MAX));
        if let Some(first_h) = u.first().and_then(|&i| hs.get(i)).and_then(|h| h.first())
            && !is_known(first_h.objective.as_deref())
            && !is_known(first_h.input_digest.as_deref())
        {
            fallbacks = fallbacks.saturating_add(1);
        }

        for &idx in u {
            let Some(h) = hs.get(idx) else {
                continue;
            };
            attempts_cnt = attempts_cnt.saturating_add(u64::try_from(h.len()).unwrap_or(u64::MAX));
            if !h.last().is_some_and(accepted) {
                obj_acc = false;
            }
            match first_scored(h) {
                Some(fs) => {
                    if !accepted(fs) {
                        obj_fp = false;
                    }
                }
                None => {
                    obj_scored = false;
                    obj_fp = false;
                }
            }
            for a in h {
                if a.state != AttemptState::Reviewed {
                    obj_pending = true;
                }
                if a.critical {
                    obj_crit = true;
                }
                if a.reopened {
                    obj_reop = true;
                }
                match a.duration {
                    Some(d) => obj_dur = obj_dur.saturating_add(d.get()),
                    None => obj_dur_ok = false,
                }
                match a.tokens {
                    Some(t) => obj_tok = obj_tok.saturating_add(t.get()),
                    None => obj_tok_ok = false,
                }
                match a.fresh {
                    Some(f) => obj_fresh = obj_fresh.saturating_add(f.get()),
                    None => obj_fresh_ok = false,
                }
            }
        }
        if obj_acc {
            accepted_cnt = accepted_cnt.saturating_add(1);
        }
        if obj_pending {
            pending_cnt = pending_cnt.saturating_add(1);
        }
        if obj_scored {
            scored_cnt = scored_cnt.saturating_add(1);
        }
        if obj_fp {
            first_pass_cnt = first_pass_cnt.saturating_add(1);
        }
        if obj_crit {
            critical_cnt = critical_cnt.saturating_add(1);
        }
        if obj_reop {
            reopened_cnt = reopened_cnt.saturating_add(1);
        }
        dur_vals.push(obj_dur_ok.then_some(obj_dur));
        if obj_tok_ok {
            all_tok_sum = all_tok_sum.saturating_add(obj_tok);
        } else {
            all_tok_present = false;
        }
        if obj_fresh_ok {
            all_fresh_sum = all_fresh_sum.saturating_add(obj_fresh);
        } else {
            all_fresh_present = false;
        }
    }

    let obj_total = u64::try_from(parents.len()).unwrap_or(u64::MAX);
    let first_pass_bps = (scored_cnt > 0).then(|| ratio_bps(first_pass_cnt, scored_cnt));
    let acceptance_rate_bps = (obj_total > 0).then(|| ratio_bps(accepted_cnt, obj_total));
    let tokens_per_accept =
        (all_tok_present && accepted_cnt > 0 && pending_cnt == 0 && obj_total > 0)
            .then(|| div_round_u64(all_tok_sum, accepted_cnt));
    let fresh_per_accept =
        (all_fresh_present && accepted_cnt > 0 && pending_cnt == 0 && obj_total > 0)
            .then(|| div_round_u64(all_fresh_sum, accepted_cnt));
    let corrections =
        u64::try_from(events.iter().filter(|e| e.kind == "correct").count()).unwrap_or(u64::MAX);

    Ok(OutcomesSummary {
        objectives: obj_total,
        accepted: accepted_cnt,
        tasks: tasks_cnt,
        attempts: attempts_cnt,
        pending: pending_cnt,
        scored: scored_cnt,
        first_pass: first_pass_cnt,
        critical: critical_cnt,
        reopened: reopened_cnt,
        unresolved: obj_total.saturating_sub(accepted_cnt),
        task_fallbacks: fallbacks,
        first_pass_bps,
        acceptance_rate_bps,
        recovery: recovery_costs(&hs, &parents),
        duration_ms: distribution(&dur_vals),
        tokens_per_accept,
        fresh_per_accept,
        corrections,
    })
}

/// Evaluation metrics for a ranker policy inside [`CompareRankersResult`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RankerScore {
    /// Paired objectives evaluated.
    pub objectives: u64,
    /// Accepted outcomes.
    pub accepted: u64,
    /// Mean Brier score in micro-units (`10^-6`).
    pub brier_micro: Option<u64>,
    /// Mean tokens per accepted objective.
    pub tokens_per_accept: Option<u64>,
}

/// Output of [`compare_rankers`] matching `analytics.py:compare_rankers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompareRankersResult {
    /// Eligible training tasks.
    pub training_tasks: u64,
    /// Holdout tasks found.
    pub holdout_tasks: u64,
    /// Holdout objectives grouped for comparison.
    pub paired_objectives: u64,
    /// Holdout tasks lacking known `objective` or `source_group`.
    pub ungrouped_holdout_tasks: u64,
    /// Exclusion reason counts.
    pub excluded: BTreeMap<String, u64>,
    /// Observed prediction counts per ranker policy.
    pub observed_predictions: BTreeMap<String, u64>,
    /// Paired score for `shadow-3` rules ranker.
    pub rules: Option<RankerScore>,
    /// Paired score for neighbor ranker.
    pub neighbors: Option<RankerScore>,
    /// Fixed decision label pending independent gate.
    pub decision: &'static str,
}

/// Compares `shadow-3` rules against the integer neighbor ranker on paired holdout objectives.
pub fn compare_rankers(attempts: &[Attempt]) -> CompareRankersResult {
    let hs = collect_histories(attempts, true);
    let holdouts: Vec<Vec<Attempt>> = hs
        .iter()
        .filter(|h| h.first().is_some_and(is_holdout))
        .cloned()
        .collect();
    let non_holdouts: Vec<Vec<Attempt>> = hs
        .iter()
        .filter(|h| h.first().is_some_and(|f| !is_holdout(f)))
        .cloned()
        .collect();

    let mut w_obj = BTreeSet::new();
    let mut w_dig = BTreeSet::new();
    let mut w_grp = BTreeSet::new();
    for h in &holdouts {
        if let Some(f) = h.first() {
            if let Some(o) = f.objective.as_deref().filter(|s| is_known(Some(s))) {
                w_obj.insert(o);
            }
            if let Some(d) = f.input_digest.as_deref().filter(|s| is_known(Some(s))) {
                w_dig.insert(d);
            }
            if let Some(g) = f.source_group.as_deref().filter(|s| is_known(Some(s))) {
                w_grp.insert(g);
            }
        }
    }
    let sep_idx = separate(&non_holdouts, &w_obj, &w_dig, &w_grp);
    let sep: Vec<Vec<Attempt>> = sep_idx
        .iter()
        .filter_map(|&i| non_holdouts.get(i).cloned())
        .collect();
    let sep_units = linked_units(&sep);
    let eligible_sel: BTreeSet<usize> = sep
        .iter()
        .enumerate()
        .filter_map(|(i, h)| {
            let f = h.first()?;
            (is_known(f.source_group.as_deref())
                && is_known(f.objective.as_deref())
                && is_known(f.input_digest.as_deref()))
            .then_some(i)
        })
        .collect();
    let train_idx = whole_groups(&eligible_sel, &sep_units);
    let train: Vec<Vec<Attempt>> = train_idx
        .iter()
        .filter_map(|&i| sep.get(i).cloned())
        .collect();
    let train_units = linked_units(&train);

    let mut paired: BTreeMap<&str, Vec<&Vec<Attempt>>> = BTreeMap::new();
    for h in &holdouts {
        if let Some(f) = h.first()
            && let Some(obj) = f.objective.as_deref().filter(|s| is_known(Some(s)))
            && is_known(f.source_group.as_deref())
        {
            paired.entry(obj).or_default().push(h);
        }
    }
    let mut digest_counts: BTreeMap<&str, u64> = BTreeMap::new();
    for sample in paired.values() {
        let unique: BTreeSet<&str> = sample
            .iter()
            .filter_map(|h| h.first()?.input_digest.as_deref())
            .collect();
        for d in unique {
            *digest_counts.entry(d).or_insert(0) += 1;
        }
    }

    let mut excluded: BTreeMap<String, u64> = BTreeMap::new();
    let mut avail: BTreeMap<String, u64> = BTreeMap::new();
    let mut rules_scores: Vec<(bool, u64, u64)> = Vec::new();
    let mut neigh_scores: Vec<(bool, u64, u64)> = Vec::new();
    let grouped_holdout_count: usize = paired.values().map(Vec::len).sum();

    for sample in paired.values() {
        let Some(row) = sample.first().and_then(|h| h.first()) else {
            continue;
        };
        if sample.iter().any(|h| retry_drifted(h)) {
            *excluded.entry("changed retry".to_string()).or_insert(0) += 1;
            continue;
        }
        let Some(dig) = row.input_digest.as_deref().filter(|s| is_known(Some(s))) else {
            *excluded.entry("unmatched".to_string()).or_insert(0) += 1;
            continue;
        };
        let unmatched = sample.iter().any(|h| {
            h.first().is_none_or(|f| {
                f.input_digest.as_deref() != Some(dig)
                    || f.source_group != row.source_group
                    || f.family != row.family
                    || f.complexity != row.complexity
                    || f.difficulty != row.difficulty
                    || f.operation != row.operation
                    || f.role != row.role
                    || f.sources != row.sources
                    || f.profile != row.profile
            })
        });
        if unmatched {
            *excluded.entry("unmatched".to_string()).or_insert(0) += 1;
            continue;
        }
        if digest_counts.get(dig).copied().unwrap_or(0) > 1 {
            *excluded
                .entry("repeated holdout input".to_string())
                .or_insert(0) += 1;
            continue;
        }
        let mut actual: BTreeMap<(&str, &str), &Vec<Attempt>> = BTreeMap::new();
        for &h in sample {
            if let Some(f) = h.first() {
                actual.insert((f.model.as_str(), f.effort.as_str()), h);
            }
        }
        if actual.len() < 2 || actual.len() != sample.len() {
            *excluded
                .entry("missing distinct settings".to_string())
                .or_insert(0) += 1;
            continue;
        }
        let incomplete = sample.iter().any(|h| {
            h.iter()
                .any(|a| a.state != AttemptState::Reviewed || a.tokens.is_none())
                || h.last()
                    .is_some_and(|a| a.verdict == Some(Verdict::Environment))
        });
        if incomplete {
            *excluded.entry("incomplete".to_string()).or_insert(0) += 1;
            continue;
        }
        let cutoff = sample
            .iter()
            .filter_map(|h| h.first().map(|a| a.attempt.get()))
            .min()
            .unwrap_or(0);
        let earlier_sel: BTreeSet<usize> = train
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                h.iter()
                    .all(|a| {
                        a.state == AttemptState::Reviewed
                            && a.review.unwrap_or(a.attempt).get() < cutoff
                    })
                    .then_some(i)
            })
            .collect();
        let earlier_idx = whole_groups(&earlier_sel, &train_units);
        let earlier: Vec<Vec<Attempt>> = earlier_idx
            .iter()
            .filter_map(|&i| train.get(i).cloned())
            .collect();
        let comp_idx: Vec<usize> = earlier
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let f = h.first()?;
                (f.family == row.family
                    && f.complexity == row.complexity
                    && f.difficulty == row.difficulty)
                    .then_some(i)
            })
            .collect();
        let now_secs = row.resolved_at_epoch.or(row.reviewed_epoch).unwrap_or(0);
        let r_pick = recommend(
            &earlier,
            &comp_idx,
            &RecommendQuery {
                operation: row.operation.as_deref(),
                role: Some(row.role.as_str()).filter(|v| *v != "unknown"),
                sources: Some(row.sources.as_str()).filter(|v| *v != "unknown"),
                risk: Some(row.risk.as_str()).filter(|v| *v != "unknown"),
                profile: Some(row.profile.as_str()).filter(|v| *v != "unknown"),
                ..Default::default()
            },
            now_secs,
        )
        .recommendation
        .map(|c| {
            let milli = parse_fixed3_milli(&c.estimated_pass).unwrap_or(0);
            (c.model, c.effort, milli)
        });
        let n_pick = neighbor_rank(&earlier, row, now_secs);

        let r_hit = r_pick
            .as_ref()
            .is_some_and(|(m, e, _)| actual.contains_key(&(m.as_str(), e.as_str())));
        let n_hit = n_pick
            .as_ref()
            .is_some_and(|(m, e, _)| actual.contains_key(&(m.as_str(), e.as_str())));
        if r_hit {
            *avail.entry("rules".to_string()).or_insert(0) += 1;
        }
        if n_hit {
            *avail.entry("neighbors".to_string()).or_insert(0) += 1;
        }
        if !r_hit || !n_hit {
            *excluded
                .entry("no paired prediction".to_string())
                .or_insert(0) += 1;
            continue;
        }
        if let (Some((rm, re, rp)), Some((nm, ne, np))) = (r_pick, n_pick)
            && let (Some(rh), Some(nh)) = (
                actual.get(&(rm.as_str(), re.as_str())),
                actual.get(&(nm.as_str(), ne.as_str())),
            )
        {
            rules_scores.push(score_pick(rh, rp));
            neigh_scores.push(score_pick(nh, np));
        }
    }

    CompareRankersResult {
        training_tasks: u64::try_from(train.len()).unwrap_or(u64::MAX),
        holdout_tasks: u64::try_from(holdouts.len()).unwrap_or(u64::MAX),
        paired_objectives: u64::try_from(paired.len()).unwrap_or(u64::MAX),
        ungrouped_holdout_tasks: u64::try_from(
            holdouts.len().saturating_sub(grouped_holdout_count),
        )
        .unwrap_or(u64::MAX),
        excluded,
        observed_predictions: avail,
        rules: aggregate_ranker_score(&rules_scores),
        neighbors: aggregate_ranker_score(&neigh_scores),
        decision: "retain rules pending independent gate",
    }
}

/// One row of [`ArchiveRankersResult`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveComparisonRow {
    /// Cohort label (`matched`, `eligible`, or `historical`).
    pub cohort: String,
    /// Family label.
    pub family: String,
    /// Model identifier.
    pub model: String,
    /// Effort identifier.
    pub effort: String,
    /// Total cases.
    pub cases: u64,
    /// Scored cases.
    pub scored: u64,
    /// Passed cases.
    pub passed: u64,
    /// Token-measured cases.
    pub measured: u64,
    /// Tokens per accepted case, when fully measured.
    pub tokens_per_accept: Option<u64>,
    /// Fresh-token-measured cases.
    pub fresh_measured: u64,
    /// Fresh tokens per accepted case, when fully measured.
    pub fresh_per_accept: Option<u64>,
    /// Duration-measured cases.
    pub timed: u64,
    /// Duration in ms per accepted case, when fully measured.
    pub ms_per_accept: Option<u64>,
}

/// Output of [`archive_rankers`] matching `analytics.py:archive_rankers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchiveRankersResult {
    /// Latest ledger sequence included.
    pub through: i64,
    /// Retrospective disclaimer status.
    pub status: &'static str,
    /// Unique comparison inputs.
    pub inputs: u64,
    /// Total observations across comparison inputs.
    pub observations: u64,
    /// Per-`(cohort, family, setting)` breakdown rows.
    pub comparisons: Vec<ArchiveComparisonRow>,
    /// Always `false` for retrospective archives.
    pub eligible_for_pilot: bool,
}

/// Summarizes retrospective comparison archives matching `analytics.py:archive_rankers`.
pub fn archive_rankers(events: &[EventRecord]) -> Result<ArchiveRankersResult, CoreError> {
    let attempts = project_attempts(events)?;
    type CompKey = (String, String, u8, u8, String, String);
    let mut comps: BTreeMap<CompKey, BTreeMap<(String, String), &Attempt>> = BTreeMap::new();
    for a in &attempts {
        if matches!(
            a.cohort,
            Cohort::Matched | Cohort::Eligible | Cohort::Historical
        ) {
            let dig = a.input_digest.clone().unwrap_or_else(|| a.task.clone());
            let key = (
                a.cohort.as_str().to_string(),
                a.family.clone(),
                a.complexity,
                a.difficulty,
                a.profile.clone(),
                dig,
            );
            let tier = (a.model.clone(), a.effort.clone());
            let entry = comps.entry(key).or_default();
            if entry.contains_key(&tier) {
                return Err(CoreError::InvalidState(
                    "Ambiguous duplicate setting on a comparison input".to_string(),
                ));
            }
            entry.insert(tier, a);
        }
    }
    type InvKey = (String, String, String, String);
    let mut inv: BTreeMap<InvKey, Vec<&Attempt>> = BTreeMap::new();
    let mut obs_count = 0u64;
    for ((cohort, family, _, _, _, _), res) in &comps {
        for ((model, effort), &a) in res {
            obs_count = obs_count.saturating_add(1);
            inv.entry((
                cohort.clone(),
                family.clone(),
                model.clone(),
                effort.clone(),
            ))
            .or_default()
            .push(a);
        }
    }
    let mut comparisons = Vec::with_capacity(inv.len());
    for ((cohort, family, model, effort), rows) in inv {
        let cases = u64::try_from(rows.len()).unwrap_or(u64::MAX);
        let scored = u64::try_from(
            rows.iter()
                .filter(|a| matches!(a.verdict, Some(v) if v.is_scored()))
                .count(),
        )
        .unwrap_or(u64::MAX);
        let passed = u64::try_from(rows.iter().filter(|a| accepted(a)).count()).unwrap_or(u64::MAX);
        let (measured, tok_sum) = sum_field(&rows, |a| a.tokens.map(|t| t.get()));
        let (fresh_measured, fresh_sum) = sum_field(&rows, |a| a.fresh.map(|t| t.get()));
        let (timed, ms_sum) = sum_field(&rows, |a| a.duration.map(|d| d.get()));
        comparisons.push(ArchiveComparisonRow {
            cohort,
            family,
            model,
            effort,
            cases,
            scored,
            passed,
            measured,
            tokens_per_accept: (measured == cases && scored == cases && passed > 0)
                .then(|| div_round_u64(tok_sum, passed)),
            fresh_measured,
            fresh_per_accept: (fresh_measured == cases && scored == cases && passed > 0)
                .then(|| div_round_u64(fresh_sum, passed)),
            timed,
            ms_per_accept: (timed == cases && scored == cases && passed > 0)
                .then(|| div_round_u64(ms_sum, passed)),
        });
    }
    Ok(ArchiveRankersResult {
        through: events.last().map_or(0, |e| e.seq.get()),
        status: "retrospective only, independent source groups unknown",
        inputs: u64::try_from(comps.len()).unwrap_or(u64::MAX),
        observations: obs_count,
        comparisons,
        eligible_for_pilot: false,
    })
}

/// First-attempt miss item inside [`WeeklyReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedMiss {
    /// Review or attempt sequence receipt ID.
    pub receipt: i64,
    /// Task family.
    pub family: String,
    /// Operation label, if recorded.
    pub operation: Option<String>,
    /// Model identifier.
    pub model: String,
    /// Effort identifier.
    pub effort: String,
    /// Attempt count in the task history.
    pub attempts: u64,
    /// Total tokens across all attempts, if completely measured.
    pub tokens: Option<u64>,
    /// True if the task later ended accepted.
    pub recovered: bool,
    /// True if the latest attempt is still unreviewed.
    pub pending: bool,
}

/// Weekly operational review report matching `analytics.py:weekly_report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WeeklyReport {
    /// Latest ledger sequence included.
    pub through: i64,
    /// Evidence status (`"recorded"` or `"unknown"`).
    pub evidence: &'static str,
    /// Active routing policy identifier.
    pub policy: &'static str,
    /// Exclusive start of the 7-day window (Unix epoch seconds).
    pub since_exclusive_epoch: i64,
    /// Inclusive end of the 7-day window (Unix epoch seconds).
    pub until_epoch: i64,
    /// Window miss coverage counts.
    pub window_coverage: BTreeMap<String, u64>,
    /// Count of first-attempt misses reviewed inside the window.
    pub misses: u64,
    /// Count of misses later recovered.
    pub recovered_misses: u64,
    /// Count of misses lacking complete token measurements.
    pub missing_tokens: u64,
    /// Total measured tokens across misses, when any exist.
    pub measured_miss_tokens: Option<u64>,
    /// Highest-cost misses (capped to 3 unless `details == true`).
    pub highest_cost_misses: Vec<ReviewedMiss>,
    /// Count of misses omitted by the summary cap.
    pub highest_cost_misses_omitted: u64,
    /// Total non-holdout tasks in snapshot.
    pub snapshot_tasks: u64,
    /// Evidence counts across non-holdout tasks.
    pub snapshot_evidence: EvidenceCounts,
    /// Count of holdout tasks in snapshot.
    pub holdout_tasks: u64,
    /// Count of tasks missing known `operation`, `role`, `sources`, or `profile`.
    pub incomplete_class: u64,
    /// Current open live lane counts.
    pub open_work_live: LaneCounts,
    /// Current open research lane counts.
    pub open_work_research: LaneCounts,
    /// Current open paired lane counts.
    pub open_work_paired: LaneCounts,
    /// Count of classes held out from prioritization candidates.
    pub excluded_classes: u64,
    /// Input comparison budget, when specified.
    pub comparison_budget: Option<u64>,
    /// Remaining unallocated budget, when `comparison_budget` is `Some`.
    pub unallocated: Option<u64>,
    /// Candidate classes (capped to 3 unless `details == true`).
    pub candidate_classes: Vec<PriorityOpportunity>,
    /// Count of candidate classes omitted by the summary cap.
    pub candidate_classes_omitted: u64,
}

/// Builds a weekly review report matching `analytics.py:weekly_report`.
pub fn weekly_report(
    events: &[EventRecord],
    until_epoch: i64,
    details: bool,
    remaining_tokens: Option<u64>,
) -> Result<WeeklyReport, CoreError> {
    let since = until_epoch
        .checked_sub(WEEK_SECS)
        .ok_or(CoreError::Overflow("weekly_report::since"))?;
    let attempts = project_attempts(events)?;
    let groups = collect_histories(&attempts, false);
    let mut coverage: BTreeMap<String, u64> = BTreeMap::new();
    let mut misses: Vec<ReviewedMiss> = Vec::new();
    let mut recovered = 0u64;
    let mut missing_tok = 0u64;
    let mut meas_sum = 0u64;
    let mut any_meas = false;

    for h in &groups {
        let Some(s) = first_scored(h) else {
            *coverage.entry("unscored".to_string()).or_insert(0) += 1;
            continue;
        };
        let Some(at) = s.reviewed_epoch else {
            *coverage.entry("missing_date".to_string()).or_insert(0) += 1;
            continue;
        };
        if at > until_epoch {
            *coverage.entry("future".to_string()).or_insert(0) += 1;
            continue;
        }
        if at <= since {
            *coverage.entry("earlier".to_string()).or_insert(0) += 1;
            continue;
        }
        *coverage.entry("in_window".to_string()).or_insert(0) += 1;
        if !accepted(s) {
            let tok = sum_all_tokens(h);
            let rec = h.last().is_some_and(accepted);
            let pend = h.last().is_some_and(|a| a.state != AttemptState::Reviewed);
            if rec {
                recovered = recovered.saturating_add(1);
            }
            match tok {
                Some(t) => {
                    any_meas = true;
                    meas_sum = meas_sum.saturating_add(t);
                }
                None => missing_tok = missing_tok.saturating_add(1),
            }
            misses.push(ReviewedMiss {
                receipt: s.review.unwrap_or(s.attempt).get(),
                family: s.family.clone(),
                operation: s.operation.clone(),
                model: s.model.clone(),
                effort: s.effort.clone(),
                attempts: u64::try_from(h.len()).unwrap_or(u64::MAX),
                tokens: tok,
                recovered: rec,
                pending: pend,
            });
        }
    }
    misses.sort_by_key(|r| {
        (
            r.tokens.is_none(),
            Reverse(r.tokens.unwrap_or(0)),
            r.receipt,
        )
    });

    let miss_total = misses.len();
    let miss_keep = if details {
        miss_total
    } else {
        miss_total.min(3)
    };
    let misses_omitted = u64::try_from(miss_total.saturating_sub(miss_keep)).unwrap_or(u64::MAX);
    let top_misses: Vec<ReviewedMiss> = misses.into_iter().take(miss_keep).collect();

    let scorecard = build_scorecard(events, &attempts);
    let pri = prioritize(&scorecard, remaining_tokens.unwrap_or(0));
    let mut cands: Vec<PriorityOpportunity> = pri
        .priorities
        .iter()
        .filter(|p| !p.reason.starts_with("hold"))
        .cloned()
        .collect();
    cands.sort_by_key(|p| !p.within_plan);
    let excluded_classes =
        u64::try_from(pri.priorities.len().saturating_sub(cands.len())).unwrap_or(u64::MAX);
    let cand_total = cands.len();
    let cand_keep = if details {
        cand_total
    } else {
        cand_total.min(3)
    };
    let cands_omitted = u64::try_from(cand_total.saturating_sub(cand_keep)).unwrap_or(u64::MAX);
    let top_cands: Vec<PriorityOpportunity> = cands.into_iter().take(cand_keep).collect();

    let all_with_holdout = collect_histories(&attempts, true);
    let holdout_tasks = u64::try_from(
        all_with_holdout
            .iter()
            .filter(|h| h.first().is_some_and(is_holdout))
            .count(),
    )
    .unwrap_or(u64::MAX);
    let incomplete_class = u64::try_from(
        groups
            .iter()
            .filter(|h| {
                h.first().is_some_and(|f| {
                    !is_known(f.operation.as_deref())
                        || f.role.as_str() == "unknown"
                        || f.sources.as_str() == "unknown"
                        || !is_known(Some(f.profile.as_str()))
                })
            })
            .count(),
    )
    .unwrap_or(u64::MAX);

    let inbox = inbox_summary(events, 0)?;

    Ok(WeeklyReport {
        through: events.last().map_or(0, |e| e.seq.get()),
        evidence: if events.is_empty() {
            "unknown"
        } else {
            "recorded"
        },
        policy: POLICY,
        since_exclusive_epoch: since,
        until_epoch,
        window_coverage: coverage,
        misses: u64::try_from(miss_total).unwrap_or(u64::MAX),
        recovered_misses: recovered,
        missing_tokens: missing_tok,
        measured_miss_tokens: any_meas.then_some(meas_sum),
        highest_cost_misses: top_misses,
        highest_cost_misses_omitted: misses_omitted,
        snapshot_tasks: u64::try_from(groups.len()).unwrap_or(u64::MAX),
        snapshot_evidence: scorecard.evidence,
        holdout_tasks,
        incomplete_class,
        open_work_live: inbox.live,
        open_work_research: inbox.research,
        open_work_paired: inbox.paired,
        excluded_classes,
        comparison_budget: remaining_tokens,
        unallocated: remaining_tokens.map(|_| pri.remaining),
        candidate_classes: top_cands,
        candidate_classes_omitted: cands_omitted,
    })
}

fn build_scorecard(events: &[EventRecord], attempts: &[Attempt]) -> ScorecardReport {
    let tasks = collect_histories(attempts, false);
    let tu = linked_units(&tasks);
    type ClassKey = (String, u8, u8, String, String, String);
    let mut classes: BTreeMap<ClassKey, Vec<usize>> = BTreeMap::new();
    for (idx, h) in tasks.iter().enumerate() {
        if let Some(f) = h.first() {
            let key = (
                f.family.clone(),
                f.complexity,
                f.difficulty,
                f.operation.clone().unwrap_or_else(|| "unknown".to_string()),
                f.role.as_str().to_string(),
                f.sources.as_str().to_string(),
            );
            classes.entry(key).or_default().push(idx);
        }
    }
    let mut priority = Vec::with_capacity(classes.len());
    for ((family, complexity, difficulty, operation, role, sources), idxs) in classes {
        let sel: BTreeSet<usize> = idxs.iter().copied().collect();
        let sc_idxs = whole_groups(&sel, &tu);
        let excluded = u64::try_from(idxs.len().saturating_sub(sc_idxs.len())).unwrap_or(u64::MAX);
        let sc: Vec<Vec<Attempt>> = sc_idxs
            .iter()
            .filter_map(|&i| tasks.get(i).cloned())
            .collect();
        let su = linked_units(&sc);
        priority.push(ClassPriorityRow {
            family,
            complexity,
            difficulty,
            operation,
            role,
            sources,
            metrics: compute_metrics(&sc),
            evidence: compute_evidence(&sc, &su),
            excluded_tasks: excluded,
            recovery: recovery_costs(&sc, &su),
        });
    }
    priority.sort_by_key(|r| {
        (
            Reverse(r.metrics.retry_tokens.unwrap_or(0)),
            Reverse(r.metrics.unresolved),
            Reverse(r.metrics.tasks),
        )
    });
    let ov = compute_metrics(&tasks);
    let cnt = compute_evidence(&tasks, &tu);
    let acc = cnt.accepted_units;
    let tokens_per_objective = match (ov.tokens, ov.tokens_per_accept) {
        (Some(tot), Some(_)) if acc > 0 => Some(div_round_u64(tot, acc)),
        _ => None,
    };
    let pending = attempts
        .iter()
        .filter(|a| a.state != AttemptState::Reviewed)
        .map(|a| PendingItem {
            task: a.task.clone(),
            receipt: a.submission.unwrap_or(a.attempt).get(),
            state: a.state.as_str().to_string(),
        })
        .collect();
    ScorecardReport {
        through: events.last().map_or(0, |e| e.seq.get()),
        policy: POLICY,
        work: ov,
        evidence: cnt,
        recovery: recovery_costs(&tasks, &tu),
        objectives: cnt.units,
        accepted_objectives: acc,
        tokens_per_objective,
        priority,
        pending,
    }
}

fn compute_metrics(groups: &[Vec<Attempt>]) -> WorkMetrics {
    let mut attempts = 0u64;
    let mut starts = 0u64;
    let mut first_pass = 0u64;
    let mut critical = 0u64;
    let mut reopened = 0u64;
    let mut acc = 0u64;
    let mut pending = 0u64;
    let mut env = 0u64;
    let mut measured = 0u64;
    let mut total_tokens = 0u64;
    let mut retry_tokens = 0u64;
    let mut retry_measured = false;
    let mut timed: Vec<Option<u64>> = Vec::with_capacity(groups.len());

    for h in groups {
        attempts = attempts.saturating_add(u64::try_from(h.len()).unwrap_or(u64::MAX));
        if h.last().is_some_and(accepted) {
            acc = acc.saturating_add(1);
        }
        if let Some(s) = first_scored(h) {
            starts = starts.saturating_add(1);
            if accepted(s) {
                first_pass = first_pass.saturating_add(1);
            }
        }
        let mut h_ms = 0u64;
        let mut h_timed = !h.is_empty();
        for a in h {
            if a.critical {
                critical = critical.saturating_add(1);
            }
            if a.reopened {
                reopened = reopened.saturating_add(1);
            }
            if a.state != AttemptState::Reviewed {
                pending = pending.saturating_add(1);
            }
            if a.verdict == Some(Verdict::Environment) {
                env = env.saturating_add(1);
            }
            if let Some(t) = a.tokens {
                measured = measured.saturating_add(1);
                total_tokens = total_tokens.saturating_add(t.get());
                if a.stage == Stage::Retry {
                    retry_measured = true;
                    retry_tokens = retry_tokens.saturating_add(t.get());
                }
            }
            match a.duration {
                Some(d) => h_ms = h_ms.saturating_add(d.get()),
                None => h_timed = false,
            }
        }
        if h_timed {
            timed.push(Some(h_ms));
        }
    }

    let dist = distribution(&timed);
    let tasks = u64::try_from(groups.len()).unwrap_or(u64::MAX);
    let tokens_per_accept = (measured > 0 && measured == attempts && pending == 0 && acc > 0)
        .then(|| div_round_u64(total_tokens, acc));
    WorkMetrics {
        tasks,
        attempts,
        starts,
        first_pass,
        critical,
        reopened,
        accepted: acc,
        pending,
        unresolved: tasks.saturating_sub(acc),
        environment: env,
        measured,
        tokens: (measured > 0).then_some(total_tokens),
        retry_tokens: retry_measured.then_some(retry_tokens),
        tokens_per_accept,
        timed: dist.measured,
        median_ms: dist.median,
        estimated_pass: (starts > 0).then(|| laplace_fixed3(first_pass, starts)),
    }
}

fn compute_evidence(groups: &[Vec<Attempt>], units: &[Vec<usize>]) -> EvidenceCounts {
    let mut grouped_starts = 0u64;
    let mut grouped_passes = 0u64;
    let mut accepted_units = 0u64;
    for u in units {
        let all_scored = u
            .iter()
            .all(|&i| groups.get(i).and_then(|h| first_scored(h)).is_some());
        if all_scored {
            grouped_starts = grouped_starts.saturating_add(1);
            if u.iter().all(|&i| {
                groups
                    .get(i)
                    .and_then(|h| first_scored(h))
                    .is_some_and(accepted)
            }) {
                grouped_passes = grouped_passes.saturating_add(1);
            }
        }
        if u.iter()
            .all(|&i| groups.get(i).and_then(|h| h.last()).is_some_and(accepted))
        {
            accepted_units = accepted_units.saturating_add(1);
        }
    }
    let unlinked_tasks = u64::try_from(
        groups
            .iter()
            .filter(|h| {
                h.first().is_some_and(|f| {
                    !is_known(f.objective.as_deref()) && !is_known(f.input_digest.as_deref())
                })
            })
            .count(),
    )
    .unwrap_or(u64::MAX);
    let source_groups: BTreeSet<&str> = groups
        .iter()
        .filter_map(|h| {
            h.first()?
                .source_group
                .as_deref()
                .filter(|s| is_known(Some(s)))
        })
        .collect();
    let units_len = u64::try_from(units.len()).unwrap_or(u64::MAX);
    let groups_len = u64::try_from(groups.len()).unwrap_or(u64::MAX);
    EvidenceCounts {
        units: units_len,
        grouped_starts,
        grouped_passes,
        accepted_units,
        linked_tasks: groups_len.saturating_sub(units_len),
        unlinked_tasks,
        source_groups: u64::try_from(source_groups.len()).unwrap_or(u64::MAX),
    }
}

fn collect_histories(attempts: &[Attempt], include_holdout: bool) -> Vec<Vec<Attempt>> {
    let mut map: BTreeMap<(Cohort, String), Vec<Attempt>> = BTreeMap::new();
    for a in attempts {
        if (include_holdout || !is_holdout(a))
            && matches!(a.cohort, Cohort::Live | Cohort::Production)
        {
            map.entry((a.cohort, a.task.clone()))
                .or_default()
                .push(a.clone());
        }
    }
    map.into_values().collect()
}

fn retry_drifted(history: &[Attempt]) -> bool {
    let Some(first) = history.first() else {
        return false;
    };
    history[1..]
        .iter()
        .any(|a| a.model != first.model || a.effort != first.effort || a.profile != first.profile)
}

fn neighbor_weight_milli(q: &Attempt, c: &Attempt) -> u64 {
    if q.family != c.family
        || q.complexity == 0
        || c.complexity == 0
        || q.difficulty == 0
        || c.difficulty == 0
    {
        return 0;
    }
    let mut w = 1_000u64;
    let d_comp = q.complexity.abs_diff(c.complexity);
    if d_comp == 1 {
        w /= 2;
    } else if d_comp > 1 {
        return 0;
    }
    let d_diff = q.difficulty.abs_diff(c.difficulty);
    if d_diff == 1 {
        w /= 2;
    } else if d_diff > 1 {
        return 0;
    }
    let mut q_fields = 3u64;
    let mut common = 3u64;
    for (qv, cv) in [
        (
            q.operation.as_deref().filter(|s| is_known(Some(s))),
            c.operation.as_deref().filter(|s| is_known(Some(s))),
        ),
        (
            is_known(Some(q.role.as_str())).then_some(q.role.as_str()),
            is_known(Some(c.role.as_str())).then_some(c.role.as_str()),
        ),
        (
            is_known(Some(q.sources.as_str())).then_some(q.sources.as_str()),
            is_known(Some(c.sources.as_str())).then_some(c.sources.as_str()),
        ),
        (
            is_known(Some(q.risk.as_str())).then_some(q.risk.as_str()),
            is_known(Some(c.risk.as_str())).then_some(c.risk.as_str()),
        ),
        (
            is_known(Some(q.profile.as_str())).then_some(q.profile.as_str()),
            is_known(Some(c.profile.as_str())).then_some(c.profile.as_str()),
        ),
    ] {
        if let Some(q_str) = qv {
            q_fields = q_fields.saturating_add(1);
            if let Some(c_str) = cv {
                if q_str != c_str {
                    return 0;
                }
                common = common.saturating_add(1);
            }
        }
    }
    (w.saturating_mul(common)) / q_fields
}

fn neighbor_rank(
    train: &[Vec<Attempt>],
    sample: &Attempt,
    now_secs: i64,
) -> Option<(String, String, u32)> {
    if sample.risk == Risk::High {
        return None;
    }
    let tu = linked_units(train);
    let unf = unfinished_siblings(train, &tu);
    let mut groups: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for (idx, h) in train.iter().enumerate() {
        let Some(first) = h.first() else {
            continue;
        };
        if unf.contains(&first.attempt) {
            continue;
        }
        let Some(s) = first_scored(h) else {
            continue;
        };
        if !is_known(Some(s.model.as_str())) || !is_known(Some(s.effort.as_str())) {
            continue;
        }
        if now_secs > 0
            && within_age(
                s.resolved_at_epoch.or(s.reviewed_epoch),
                now_secs,
                MAX_AGE_SECS,
            ) != Some(true)
        {
            continue;
        }
        if h.iter().all(|a| {
            a.tokens.is_some() && a.state == AttemptState::Reviewed && !a.critical && !a.reopened
        }) {
            groups
                .entry((s.model.clone(), s.effort.clone()))
                .or_default()
                .push(idx);
        }
    }

    let mut best: Option<(u64, String, String, u32)> = None;
    for ((model, effort), idxs) in groups {
        let sel: BTreeSet<usize> = idxs.into_iter().collect();
        let whole = whole_groups(&sel, &tu);
        let sub_hs: Vec<Vec<Attempt>> = whole
            .iter()
            .filter_map(|&i| train.get(i).cloned())
            .collect();
        let units = linked_units(&sub_hs);
        if units.is_empty() {
            continue;
        }
        let mut mass = 0u64;
        let mut w_rate = 0u128;
        let mut rate_sum = 0u64;
        let mut spend = 0u128;
        let mut wins = 0u128;
        for u in &units {
            let rate = u.iter().all(|&i| {
                sub_hs
                    .get(i)
                    .and_then(|h| first_scored(h))
                    .is_some_and(accepted)
            });
            if rate {
                rate_sum = rate_sum.saturating_add(1);
            }
            let w = u
                .iter()
                .filter_map(|&i| {
                    let h = sub_hs.get(i)?;
                    let c = first_scored(h).or_else(|| h.first())?;
                    Some(neighbor_weight_milli(sample, c))
                })
                .min()
                .unwrap_or(0);
            mass = mass.saturating_add(w);
            if rate {
                w_rate = w_rate.saturating_add(u128::from(w));
            }
            let u_tok: u128 = u
                .iter()
                .filter_map(|&i| sub_hs.get(i))
                .flat_map(|h| h.iter())
                .map(|a| u128::from(a.tokens.map_or(0, |t| t.get())))
                .sum();
            spend = spend.saturating_add(u128::from(w).saturating_mul(u_tok));
            let u_acc = u
                .iter()
                .all(|&i| sub_hs.get(i).and_then(|h| h.last()).is_some_and(accepted));
            if u_acc {
                wins = wins.saturating_add(u128::from(w));
            }
        }
        if mass < MIN_NEIGHBOR_MASS_MILLI || wins == 0 {
            continue;
        }
        // Prior in thousandths: (rate_sum + 1) / (units.len() + 2)
        let prior_milli = u128::from(rate_sum.saturating_add(1)).saturating_mul(1_000)
            / u128::from(u64::try_from(units.len()).unwrap_or(0).saturating_add(2));
        // Posterior in thousandths: (w_rate + 2 * prior_milli) / (mass + 2_000)
        let qual_milli = w_rate
            .saturating_add(prior_milli.saturating_mul(2))
            .saturating_mul(1_000)
            / u128::from(mass.saturating_add(2_000));
        if qual_milli * 10 < u128::from(MIN_PASS_BPS) {
            continue;
        }
        let cost = u64::try_from(spend.saturating_add(wins / 2) / wins).unwrap_or(u64::MAX);
        let q_u32 = u32::try_from(qual_milli).unwrap_or(u32::MAX);
        let candidate = (cost, model, effort, q_u32);
        match &best {
            None => best = Some(candidate),
            Some(cur) if candidate.0 < cur.0 => best = Some(candidate),
            _ => {}
        }
    }
    best.map(|(_, m, e, q)| (m, e, q))
}

fn score_pick(history: &[Attempt], pred_milli: u32) -> (bool, u64, u64) {
    let end_acc = history.last().is_some_and(accepted);
    let tokens = history.iter().fold(0u64, |acc, a| {
        acc.saturating_add(a.tokens.map_or(0, |t| t.get()))
    });
    let obs_milli = if first_scored(history).is_some_and(accepted) {
        1_000i128
    } else {
        0i128
    };
    let diff = i128::from(pred_milli) - obs_milli;
    // (10^-3)^2 = 10^-6 exact micro-units!
    let brier_micro = u64::try_from(diff.saturating_mul(diff)).unwrap_or(u64::MAX);
    (end_acc, tokens, brier_micro)
}

fn aggregate_ranker_score(rows: &[(bool, u64, u64)]) -> Option<RankerScore> {
    if rows.is_empty() {
        return None;
    }
    let n = u64::try_from(rows.len()).unwrap_or(u64::MAX);
    let acc = u64::try_from(rows.iter().filter(|r| r.0).count()).unwrap_or(u64::MAX);
    let tok_sum = rows
        .iter()
        .fold(0u128, |s, r| s.saturating_add(u128::from(r.1)));
    let brier_sum = rows
        .iter()
        .fold(0u128, |s, r| s.saturating_add(u128::from(r.2)));
    let brier_micro =
        u64::try_from(brier_sum.saturating_add(u128::from(n) / 2) / u128::from(n)).ok();
    let tokens_per_accept = (acc > 0).then(|| {
        u64::try_from(tok_sum.saturating_add(u128::from(acc) / 2) / u128::from(acc))
            .unwrap_or(u64::MAX)
    });
    Some(RankerScore {
        objectives: n,
        accepted: acc,
        brier_micro,
        tokens_per_accept,
    })
}

fn parse_fixed3_milli(s: &str) -> Option<u32> {
    let (w, f) = s.split_once('.')?;
    let whole: u32 = w.parse().ok()?;
    let frac: u32 = f.parse().ok()?;
    whole.checked_mul(1_000)?.checked_add(frac)
}

fn attempt_matches_query(a: &Attempt, q_lower: &str) -> bool {
    let haystack = [
        a.task.as_str(),
        a.family.as_str(),
        a.operation.as_deref().unwrap_or(""),
        a.model.as_str(),
        a.effort.as_str(),
        a.profile.as_str(),
        a.objective.as_deref().unwrap_or(""),
        a.source_group.as_deref().unwrap_or(""),
        a.worker.as_deref().unwrap_or(""),
        a.reviewer.as_deref().unwrap_or(""),
        a.verdict.map_or("", Verdict::as_str),
        a.state.as_str(),
        a.cohort.as_str(),
        a.stage.as_str(),
    ];
    haystack.iter().any(|f| f.to_lowercase().contains(q_lower))
        || a.tags.iter().any(|t| t.to_lowercase().contains(q_lower))
}

fn is_known(val: Option<&str>) -> bool {
    matches!(val, Some(s) if !s.is_empty() && s != "unknown")
}

fn sum_all_tokens(history: &[Attempt]) -> Option<u64> {
    let mut sum = 0u64;
    for a in history {
        sum = sum.checked_add(a.tokens?.get())?;
    }
    Some(sum)
}

fn sum_field(rows: &[&Attempt], f: impl Fn(&Attempt) -> Option<u64>) -> (u64, u64) {
    let mut count = 0u64;
    let mut sum = 0u64;
    for &a in rows {
        if let Some(v) = f(a) {
            count = count.saturating_add(1);
            sum = sum.saturating_add(v);
        }
    }
    (count, sum)
}

fn ratio_bps(num: u64, den: u64) -> u32 {
    if den == 0 {
        return 0;
    }
    let val = u128::from(num)
        .saturating_mul(10_000)
        .saturating_add(u128::from(den) / 2)
        / u128::from(den);
    u32::try_from(val.min(10_000)).unwrap_or(10_000)
}

fn div_round_u64(num: u64, den: u64) -> u64 {
    if den == 0 {
        return 0;
    }
    let q = (u128::from(num)).saturating_add(u128::from(den) / 2) / u128::from(den);
    u64::try_from(q).unwrap_or(u64::MAX)
}

fn format_u64_commas(val: u64) -> String {
    let s = val.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(char::from(b));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::EventSeq;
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

        let until = crate::ledger::parse_rfc3339_epoch_secs("2026-12-12T00:00:00Z").unwrap_or(0);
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
