//! Exact zero-float `shadow-3` routing recommender, recovery accounting, and catalog builder.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::longhorizen_core::error::CoreError;
use crate::longhorizen_core::grouping::{linked_units, unfinished_siblings};
use crate::longhorizen_core::ledger::{Attempt, EventRecord, accepted, first_scored, is_holdout, pending_live, project_attempts};
use crate::longhorizen_core::types::{
    AttemptState, Cohort, EventSeq, Family, FixedDecimal3, MAX_AGE_SECS, MIN_PASS_BPS, MIN_STARTS,
    Operation, POLICY, Risk, Stage,
};
use crate::longhorizen_core::util::div_round_u64;

/// Checks whether a timestamp epoch lies within `[now_secs - max_age_secs, now_secs]`.
pub const fn within_age(epoch_secs: Option<i64>, now_secs: i64, max_age_secs: i64) -> Option<bool> {
    let Some(at) = epoch_secs else { return None; };
    if at > now_secs { return Some(false); }
    let Some(age) = now_secs.checked_sub(at) else { return None; };
    Some(age >= 0 && age < max_age_secs)
}

/// Exact integer quality floor check: `(passed + 1) / (starts + 2) >= MIN_PASS_BPS / 10_000`.
pub const fn laplace_meets_floor(passed: u64, starts: u64) -> bool {
    (passed as u128).saturating_add(1).saturating_mul(10_000)
        >= (starts as u128).saturating_add(2).saturating_mul(MIN_PASS_BPS as u128)
}

/// Exact integer Laplace pass estimate rounded to 3 fractional digits (`(passed + 1) / (starts + 2)`).
pub fn laplace_fixed3(passed: u64, starts: u64) -> FixedDecimal3 {
    let q = div_round_u64(u128::from(passed).saturating_add(1).saturating_mul(1_000), u128::from(starts).saturating_add(2));
    FixedDecimal3::from_thousandths(u32::try_from(q).unwrap_or(u32::MAX))
}

/// Recovery statistics across linked task units using integer arithmetic only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryStats {
    #[doc = "Total linked units considered."] pub units: u64,
    #[doc = "Fully reviewed units with a scored first answer."] pub reviewed: u64,
    #[doc = "Units that needed a follow-up attempt after their first scored attempt."] pub retried: u64,
    #[doc = "Units that missed initially and later ended accepted."] pub rescued: u64,
    #[doc = "Units with complete token metering across all attempts."] pub metered: u64,
    #[doc = "Retried units that are fully token-metered."] pub metered_retries: u64,
    #[doc = "Total tokens spent before the first scored attempt."] pub before_first_tokens: Option<u64>,
    #[doc = "Total tokens spent on the first scored attempt across metered units."] pub first_tokens: Option<u64>,
    #[doc = "Total tokens spent on follow-up attempts across metered units."] pub followup_tokens: Option<u64>,
    #[doc = "Integer-rounded mean follow-up tokens across retried metered units."] pub mean_when_retried: Option<u64>,
    #[doc = "Integer-rounded mean follow-up tokens across all metered units."] pub mean_followup: Option<u64>,
    #[doc = "Integer-rounded mean end-to-end tokens across all metered units."] pub mean_path: Option<u64>,
}

/// Computes exact integer recovery costs over a selected set of task histories.
pub fn recovery_costs(groups: &[Vec<Attempt>], units: &[Vec<usize>]) -> RecoveryStats {
    let (mut closed, mut retried, mut rescued, mut metered, mut metered_retries) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut before, mut initial, mut repairs) = (0u64, 0u64, 0u64);
    let sum_tok = |s: &[Attempt]| s.iter().fold(0u64, |a, x| a.saturating_add(x.tokens.map_or(0, |t| t.get())));
    for unit in units {
        let Some(ready) = unit.iter().map(|&idx| {
            let h = groups.get(idx)?;
            let pos = h.iter().position(|a| matches!(a.verdict, Some(v) if v.is_scored()))?;
            h.iter().all(|a| a.state == AttemptState::Reviewed).then_some((h.as_slice(), pos))
        }).collect::<Option<Vec<_>>>() else { continue; };
        closed = closed.saturating_add(1);
        let fu = ready.iter().any(|&(h, pos)| pos.saturating_add(1) < h.len());
        if fu { retried = retried.saturating_add(1); }
        if ready.iter().any(|&(h, pos)| h.get(pos).is_some_and(|a| !accepted(a)))
            && ready.iter().all(|&(h, _)| h.last().is_some_and(accepted))
        {
            rescued = rescued.saturating_add(1);
        }
        if !ready.iter().all(|&(h, _)| h.iter().all(|a| a.tokens.is_some())) { continue; }
        metered = metered.saturating_add(1);
        if fu { metered_retries = metered_retries.saturating_add(1); }
        for (h, pos) in ready {
            before = before.saturating_add(sum_tok(&h[..pos]));
            if let Some(s) = h.get(pos) { initial = initial.saturating_add(s.tokens.map_or(0, |t| t.get())); }
            repairs = repairs.saturating_add(sum_tok(&h[pos.saturating_add(1)..]));
        }
    }
    let total = before.saturating_add(initial).saturating_add(repairs);
    RecoveryStats {
        units: to_u64(units.len()), reviewed: closed, retried, rescued, metered, metered_retries,
        before_first_tokens: (metered > 0).then_some(before),
        first_tokens: (metered > 0).then_some(initial),
        followup_tokens: (metered > 0).then_some(repairs),
        mean_when_retried: (metered_retries > 0).then(|| div_round_u64(u128::from(repairs), u128::from(metered_retries))),
        mean_followup: (metered > 0).then(|| div_round_u64(u128::from(repairs), u128::from(metered))),
        mean_path: (metered > 0).then(|| div_round_u64(u128::from(total), u128::from(metered))),
    }
}

/// Optional filters passed to [`recommend`].
#[derive(Debug, Clone, Default)]
pub struct RecommendQuery<'a> {
    #[doc = "Operation filter (when known)."] pub operation: Option<&'a str>,
    #[doc = "Role filter (when known)."] pub role: Option<&'a str>,
    #[doc = "Sources filter (when known)."] pub sources: Option<&'a str>,
    #[doc = "Risk level (`low` excludes `high` history; `high` forces manual hold)."] pub risk: Option<&'a str>,
    #[doc = "Profile filter (e.g., `\"provider-defaults\"`)."] pub profile: Option<&'a str>,
    #[doc = "Remaining token allowance cap (optional)."] pub remaining_tokens: Option<u64>,
    #[doc = "Capacity percentage remaining (`<= 5` triggers `\"capacity reserve\"` hold)."] pub capacity: Option<u8>,
}

/// One candidate `(model, effort)` setting evaluated by `shadow-3`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingCandidate {
    #[doc = "Normalized model name."] pub model: String,
    #[doc = "Normalized effort level."] pub effort: String,
    #[doc = "Grouped independent starts."] pub starts: u64,
    #[doc = "Raw task starts before grouping."] pub task_starts: u64,
    #[doc = "Excluded tasks to preserve whole objectives."] pub excluded_tasks: u64,
    #[doc = "Recovery cost breakdown."] pub recovery: RecoveryStats,
    #[doc = "Accepted grouped units."] pub accepted_units: u64,
    #[doc = "Passed first attempts across grouped units."] pub passed: u64,
    #[doc = "Laplace pass estimate formatted as 3 decimals (`\"0.778\"`)."] pub estimated_pass: String,
    #[doc = "Tokens per accepted grouped unit (only when all attempts are metered and reviewed)."] pub tokens_per_accept: Option<u64>,
    #[doc = "Number of tasks missing requested class/profile labels."] pub unknown_labels: u64,
    #[doc = "Hold reason preventing recommendation, or `None` when eligible."] pub hold: Option<&'static str>,
}

/// Output of [`recommend`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecommendResult {
    #[doc = "Policy identifier (`\"shadow-3\"`)."] pub policy: &'static str,
    #[doc = "Best eligible setting, when all quality/sample/cost gates pass."] pub recommendation: Option<SettingCandidate>,
    #[doc = "All evaluated candidates sorted deterministically."] pub alternatives: Vec<SettingCandidate>,
    #[doc = "Top-level explanation string."] pub reason: &'static str,
}

/// Evaluates `shadow-3` routing recommendations over `candidate_indices` inside `population`.
pub fn recommend(
    population: &[Vec<Attempt>],
    candidate_indices: &[usize],
    query: &RecommendQuery<'_>,
    now_secs: i64,
) -> RecommendResult {
    let pop_units = linked_units(population);
    let unfinished = unfinished_siblings(population, &pop_units);
    let task_to_unit = build_task_to_unit(&pop_units, population.len());
    recommend_with_units(population, candidate_indices, query, now_secs, &pop_units, &unfinished, &task_to_unit)
}

/// Evaluates `shadow-3` routing recommendations using precomputed `pop_units`, `unfinished`, and `task_to_unit`.
pub fn recommend_with_units(
    population: &[Vec<Attempt>],
    candidate_indices: &[usize],
    query: &RecommendQuery<'_>,
    now_secs: i64,
    pop_units: &[Vec<usize>],
    unfinished: &BTreeSet<EventSeq>,
    task_to_unit: &[usize],
) -> RecommendResult {
    let q_traits = [query.operation, query.role, query.sources, query.profile];
    let mut by_setting: BTreeMap<(&str, &str), Vec<usize>> = BTreeMap::new();
    for &idx in candidate_indices {
        let Some(h) = population.get(idx) else { continue; };
        let (Some(first_ev), Some(s)) = (h.first(), first_scored(h)) else { continue; };
        if (query.risk == Some("low") && first_ev.risk == Risk::High)
            || !is_recent(s, now_secs)
            || q_traits.into_iter().zip(history_traits(s, first_ev)).any(|(w, a)| !matches_trait(w, a))
        {
            continue;
        }
        by_setting.entry((s.model.as_str(), s.effort.as_str())).or_default().push(idx);
    }

    let mut results = Vec::with_capacity(by_setting.len());
    for ((model, effort), cands) in by_setting {
        let cand_set: BTreeSet<usize> = cands.iter().copied().collect();
        let matched_units = whole_units_indexed(&cand_set, pop_units, task_to_unit);
        let matched_count: usize = matched_units.iter().map(Vec::len).sum();
        let excluded = to_u64(cands.len().saturating_sub(matched_count));
        let has_incomplete_sibling = cands.iter().any(|&idx| {
            population.get(idx).and_then(|h| h.first()).is_some_and(|a| unfinished.contains(&a.attempt))
        });
        if matched_units.is_empty() {
            results.push(SettingCandidate {
                model: model.to_owned(), effort: effort.to_owned(), starts: 0, task_starts: 0,
                excluded_tasks: excluded, recovery: recovery_costs(population, &[]),
                accepted_units: 0, passed: 0, estimated_pass: "0.000".to_string(),
                tokens_per_accept: None, unknown_labels: 0,
                hold: Some(if has_incomplete_sibling { "incomplete linked work" } else { "partial objective" }),
            });
            continue;
        }

        let rec = recovery_costs(population, &matched_units);
        let (grouped_starts, grouped_passes, accepted_units) = unit_rollup(population, &matched_units);
        let (mut task_starts, mut critical_cnt, mut reopened_cnt, mut pending_cnt) = (0u64, 0u64, 0u64, 0u64);
        let (mut total_attempts, mut metered_attempts, mut total_tokens, mut unknown_labels) = (0u64, 0u64, 0u64, 0u64);
        for h in matched_units.iter().flatten().filter_map(|&idx| population.get(idx)) {
            let scored = first_scored(h);
            if scored.is_some() { task_starts = task_starts.saturating_add(1); }
            for a in h {
                total_attempts = total_attempts.saturating_add(1);
                if a.critical { critical_cnt = critical_cnt.saturating_add(1); }
                if a.reopened { reopened_cnt = reopened_cnt.saturating_add(1); }
                if a.state != AttemptState::Reviewed { pending_cnt = pending_cnt.saturating_add(1); }
                if let Some(t) = a.tokens { metered_attempts = metered_attempts.saturating_add(1); total_tokens = total_tokens.saturating_add(t.get()); }
            }
            if let (Some(f), Some(s)) = (h.first(), scored) {
                if q_traits.into_iter().zip(history_traits(s, f)).any(|(w, a)| is_wanted_unknown(w, a)) {
                    unknown_labels = unknown_labels.saturating_add(1);
                }
            }
        }
        let fc = (total_attempts > 0 && metered_attempts == total_attempts && pending_cnt == 0 && accepted_units > 0)
            .then(|| div_round_u64(u128::from(total_tokens), u128::from(accepted_units)));
        let hold = [
            (query.risk == Some("high"), "manual decision"),
            (critical_cnt > 0, "critical error requires review"),
            (reopened_cnt > 0, "reopened task requires review"),
            (has_incomplete_sibling, "incomplete linked work"),
            (query.capacity.is_some_and(|c| c <= 5), "capacity reserve"),
            (!is_known(Some(model)) || !is_known(Some(effort)), "unknown setting"),
            (grouped_starts < MIN_STARTS, "sparse evidence"),
            (unknown_labels > 0, "incomplete class labels"),
            (fc.is_none(), "incomplete cost or review"),
            (!laplace_meets_floor(grouped_passes, grouped_starts), "below quality floor"),
            (query.remaining_tokens.zip(fc).is_some_and(|(rem, cost)| cost > rem), "over allowance"),
        ]
        .into_iter()
        .find_map(|(cond, msg)| cond.then_some(msg));

        results.push(SettingCandidate {
            model: model.to_owned(), effort: effort.to_owned(), starts: grouped_starts, task_starts,
            excluded_tasks: excluded, recovery: rec, accepted_units, passed: grouped_passes,
            estimated_pass: laplace_fixed3(grouped_passes, grouped_starts).to_decimal_string(),
            tokens_per_accept: fc, unknown_labels, hold,
        });
    }

    results.sort_by(|a, b| {
        fn k(c: &SettingCandidate) -> (bool, u64, Reverse<&str>, &str, &str) {
            (c.hold.is_some(), c.tokens_per_accept.unwrap_or(u64::MAX), Reverse(c.estimated_pass.as_str()), c.model.as_str(), c.effort.as_str())
        }
        k(a).cmp(&k(b))
    });
    let pick = results.first().filter(|r| r.hold.is_none()).cloned();
    let reason = if pick.is_some() {
        "lowest observed tokens through acceptance"
    } else {
        results.first().and_then(|r| r.hold).unwrap_or("no comparable recent evidence")
    };
    RecommendResult { policy: POLICY, recommendation: pick, alternatives: results, reason }
}

/// Scoped entry inside a [`CatalogBucket`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogScope {
    #[doc = "Raw starts recorded for this scope."] pub starts: u64,
    #[doc = "First-pass count recorded for this scope."] pub passes: u64,
    #[doc = "Recommended setting for this scope, if eligible."] pub suggestion: Option<SettingCandidate>,
    #[doc = "Selection or hold reason."] pub reason: String,
}

/// Bucket entry inside [`CatalogSnapshot`] keyed by `"{family}/{complexity}/{difficulty}"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogBucket {
    #[doc = "Raw non-comparison starts in this bucket."] pub starts: u64,
    #[doc = "Accepted first passes in this bucket."] pub passes: u64,
    #[doc = "Comparison answers in this bucket."] pub comparisons: u64,
    #[doc = "Starts with both tokens and seconds measured."] pub measured: u64,
    #[doc = "Bucket-level fallback recommendation, when eligible."] pub suggestion: Option<SettingCandidate>,
    #[doc = "Selection or hold reason for the bucket."] pub reason: String,
    #[doc = "Scoped recommendations keyed by `\"{operation}/{role}/{sources}\"`."] pub scopes: BTreeMap<String, CatalogScope>,
}

/// Cross-project `catalog-v1.json` snapshot compatible with Entomatical and Entomatica.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogSnapshot {
    #[doc = "Schema version (`1`)."] pub version: u8,
    #[doc = "Latest event sequence included in this snapshot."] pub through: i64,
    #[doc = "Active policy identifier (`\"shadow-3\"`)."] pub policy: &'static str,
    #[doc = "Pending compact research calls."] pub pending: u64,
    #[doc = "Pending live unpaired submissions."] pub pending_live: u64,
    #[doc = "Pending live submissions that have both tokens and seconds measured."] pub pending_live_metered: u64,
    #[doc = "Bucket map keyed by `\"family/complexity/difficulty\"`."] pub buckets: BTreeMap<String, CatalogBucket>,
}

/// Builds a [`CatalogSnapshot`] directly from projected events, matching `hub.py:catalog_snapshot`.
pub fn catalog_snapshot(events: &[EventRecord], now_secs: i64) -> Result<CatalogSnapshot, CoreError> {
    let Some(last_ev) = events.last() else {
        return Err(CoreError::InvalidState("no scored history; sync ledgers before exporting catalog".to_string()));
    };
    let attempts = project_attempts(events)?;
    let pop = collect_histories(&attempts, false);
    let pop_units = linked_units(&pop);
    let unfinished = unfinished_siblings(&pop, &pop_units);
    let task_to_unit = build_task_to_unit(&pop_units, pop.len());

    let mut bucket_indices: BTreeMap<(&str, u8, u8), Vec<usize>> = BTreeMap::new();
    for (idx, h) in pop.iter().enumerate() {
        if let Some(f) = h.first() { bucket_indices.entry((f.family.as_str(), f.complexity, f.difficulty)).or_default().push(idx); }
    }
    let mut buckets: BTreeMap<String, CatalogBucket> = BTreeMap::new();
    for a in attempts.iter().filter(|a| {
        !a.is_call && !is_holdout(a) && matches!(a.verdict, Some(v) if v.is_scored())
            && matches!(a.stage, Stage::Comparison | Stage::Start) && Family::parse_str(&a.family).is_some()
    }) {
        let entry = buckets.entry(format!("{}/{}/{}", a.family, a.complexity, a.difficulty)).or_insert_with(|| CatalogBucket {
            starts: 0, passes: 0, comparisons: 0, measured: 0, suggestion: None,
            reason: "no comparable recent evidence".to_string(), scopes: BTreeMap::new(),
        });
        if a.stage == Stage::Comparison {
            entry.comparisons = entry.comparisons.saturating_add(1);
        } else {
            entry.starts = entry.starts.saturating_add(1);
            if accepted(a) { entry.passes = entry.passes.saturating_add(1); }
            if a.tokens.is_some() && a.duration.is_some() { entry.measured = entry.measured.saturating_add(1); }
        }
    }

    let rec = |idxs: &[usize], q: &RecommendQuery<'_>| recommend_with_units(&pop, idxs, q, now_secs, &pop_units, &unfinished, &task_to_unit);
    for ((family, c, d), indices) in bucket_indices {
        let Some(bucket) = buckets.get_mut(&format!("{family}/{c}/{d}")) else { continue; };
        let bp = recent_profiles(&pop, &indices, now_secs);
        let b_rec = if bp.contains("provider-defaults") && bp.len() > 1 {
            let iso = rec(&indices, &RecommendQuery { profile: Some("provider-defaults"), ..Default::default() });
            if iso.recommendation.is_some() { iso } else { rec(&indices, &RecommendQuery::default()) }
        } else {
            rec(&indices, &RecommendQuery::default())
        };
        bucket.suggestion = b_rec.recommendation;
        bucket.reason = b_rec.reason.to_string();

        let mut scope_map: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for &idx in &indices {
            let Some(st) = pop.get(idx).and_then(|h| first_scored(h).or_else(|| h.first())) else { continue };
            if let Some(op) = st.operation.as_deref().filter(|o| Operation::parse_str(o).is_some()) {
                scope_map.entry(format!("{op}/{}/{}", st.role.as_str(), st.sources.as_str())).or_default().push(idx);
            }
        }
        for (sname, rows) in scope_map {
            let mut parts = sname.split('/');
            let (Some(op), Some(role), Some(src)) = (parts.next(), parts.next(), parts.next()) else { continue; };
            let rp = recent_profiles(&pop, &rows, now_secs);
            let high_risk = rows.iter().any(|&idx| pop.get(idx).is_some_and(|h| {
                first_scored(h).is_some_and(|x| is_recent(x, now_secs)) && h.first().is_some_and(|f| f.risk == Risk::High)
            }));
            let (pick, reason) = if role == "unknown" || src == "unknown" || (!rp.is_empty() && rp.contains("unknown")) {
                (None, "incomplete class labels".to_string())
            } else if rp.is_empty() {
                (None, "no comparable recent evidence".to_string())
            } else if high_risk {
                (None, "manual decision".to_string())
            } else if rp.len() > 1 && !rp.contains("provider-defaults") {
                (None, "mixed profiles".to_string())
            } else {
                let profile = (rp.len() > 1).then_some("provider-defaults");
                let r = rec(&rows, &RecommendQuery { operation: Some(op), role: Some(role), sources: Some(src), profile, ..Default::default() });
                (r.recommendation, r.reason.to_string())
            };
            let (starts, passes) = rows.iter().filter_map(|&idx| first_scored(pop.get(idx)?))
                .fold((0u64, 0u64), |(s, p), a| (s.saturating_add(1), p.saturating_add(u64::from(accepted(a)))));
            bucket.scopes.insert(sname, CatalogScope { starts, passes, suggestion: pick, reason });
        }
    }

    let pend_live = pending_live(&attempts);
    Ok(CatalogSnapshot {
        version: 1, through: last_ev.seq.get(), policy: POLICY,
        pending: to_u64(attempts.iter().filter(|a| a.is_call && a.state == AttemptState::Pending).count()),
        pending_live: to_u64(pend_live.len()),
        pending_live_metered: to_u64(pend_live.iter().filter(|a| a.tokens.is_some() && a.duration.is_some()).count()),
        buckets,
    })
}

pub(crate) fn is_known(val: Option<&str>) -> bool { matches!(val, Some(s) if !s.is_empty() && s != "unknown") }

pub(crate) fn collect_histories(attempts: &[Attempt], include_holdout: bool) -> Vec<Vec<Attempt>> {
    let mut map: BTreeMap<(Cohort, &str), Vec<Attempt>> = BTreeMap::new();
    for a in attempts.iter().filter(|a| (include_holdout || !is_holdout(a)) && matches!(a.cohort, Cohort::Live | Cohort::Production)) {
        map.entry((a.cohort, a.task.as_str())).or_default().push(a.clone());
    }
    map.into_values().collect()
}

pub(crate) fn build_task_to_unit(units: &[Vec<usize>], pop_len: usize) -> Vec<usize> {
    let mut map = vec![usize::MAX; pop_len];
    for (uid, unit) in units.iter().enumerate() {
        for &idx in unit {
            if let Some(slot) = map.get_mut(idx) { *slot = uid; }
        }
    }
    map
}

pub(crate) fn whole_units_indexed(
    selected: &BTreeSet<usize>,
    units: &[Vec<usize>],
    task_to_unit: &[usize],
) -> Vec<Vec<usize>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for &idx in selected {
        let Some(&uid) = task_to_unit.get(idx) else { continue; };
        if uid == usize::MAX || !seen.insert(uid) { continue; }
        let Some(u) = units.get(uid) else { continue };
        if !u.is_empty() && u.iter().all(|i| selected.contains(i)) {
            out.push(u.clone());
        }
    }
    out
}

pub(crate) fn unit_rollup(groups: &[Vec<Attempt>], units: &[Vec<usize>]) -> (u64, u64, u64) {
    units.iter().fold((0u64, 0u64, 0u64), |(s, p, a), u| {
        let scored = u.iter().all(|&i| groups.get(i).and_then(|h| first_scored(h)).is_some());
        let passed = scored && u.iter().all(|&i| groups.get(i).and_then(|h| first_scored(h)).is_some_and(accepted));
        let acc = u.iter().all(|&i| groups.get(i).and_then(|h| h.last()).is_some_and(accepted));
        (s.saturating_add(u64::from(scored)), p.saturating_add(u64::from(passed)), a.saturating_add(u64::from(acc)))
    })
}

fn is_recent(s: &Attempt, now_secs: i64) -> bool { within_age(s.resolved_at_epoch.or(s.reviewed_epoch), now_secs, MAX_AGE_SECS) == Some(true) }
fn recent_profiles<'a>(pop: &'a [Vec<Attempt>], indices: &[usize], now_secs: i64) -> BTreeSet<&'a str> {
    indices.iter().filter_map(|&idx| first_scored(pop.get(idx)?).filter(|s| is_recent(s, now_secs)).map(|s| s.profile.as_str())).collect()
}
fn history_traits<'a>(s: &'a Attempt, f: &'a Attempt) -> [Option<&'a str>; 4] {
    let pick = |sv: &'a str, fv: &'a str| Some(sv).filter(|v| *v != "unknown").or(Some(fv));
    [s.operation.as_deref().or(f.operation.as_deref()), pick(s.role.as_str(), f.role.as_str()), pick(s.sources.as_str(), f.sources.as_str()), pick(s.profile.as_str(), f.profile.as_str())]
}
fn matches_trait(wanted: Option<&str>, actual: Option<&str>) -> bool { !is_known(wanted) || !is_known(actual) || wanted == actual }
fn is_wanted_unknown(wanted: Option<&str>, actual: Option<&str>) -> bool { is_known(wanted) && !is_known(actual) }
fn to_u64(n: usize) -> u64 { u64::try_from(n).unwrap_or(u64::MAX) }
