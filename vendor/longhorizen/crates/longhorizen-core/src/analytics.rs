//! Exact zero-float `shadow-3` routing recommender, recovery accounting, and catalog builder.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::error::CoreError;
use crate::grouping::{linked_units, unfinished_siblings, whole_groups};
use crate::ledger::{
    Attempt, EventRecord, accepted, first_scored, is_holdout, pending_live, project_attempts,
};
use crate::types::{
    AttemptState, Cohort, FixedDecimal3, MAX_AGE_SECS, MIN_PASS_BPS, MIN_STARTS, Operation, POLICY,
    Risk, Stage,
};

/// Checks whether a timestamp epoch lies within `[now_secs - max_age_secs, now_secs]`.
pub const fn within_age(epoch_secs: Option<i64>, now_secs: i64, max_age_secs: i64) -> Option<bool> {
    let Some(at) = epoch_secs else {
        return None;
    };
    if at > now_secs {
        return Some(false);
    }
    let Some(age) = now_secs.checked_sub(at) else {
        return None;
    };
    Some(age >= 0 && age < max_age_secs)
}

/// Exact integer quality floor check: `(passed + 1) / (starts + 2) >= MIN_PASS_BPS / 10_000`.
pub const fn laplace_meets_floor(passed: u64, starts: u64) -> bool {
    let lhs = (passed as u128).saturating_add(1).saturating_mul(10_000);
    let rhs = (starts as u128)
        .saturating_add(2)
        .saturating_mul(MIN_PASS_BPS as u128);
    lhs >= rhs
}

/// Exact integer Laplace pass estimate rounded to 3 fractional digits (`(passed + 1) / (starts + 2)`).
pub fn laplace_fixed3(passed: u64, starts: u64) -> FixedDecimal3 {
    let num = (passed as u128).saturating_add(1).saturating_mul(1_000);
    let den = (starts as u128).saturating_add(2);
    let rounded = num.saturating_add(den / 2) / den;
    let val = u32::try_from(rounded).unwrap_or(u32::MAX);
    FixedDecimal3::from_thousandths(val)
}

/// Recovery statistics across linked task units using integer arithmetic only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryStats {
    /// Total linked units considered.
    pub units: u64,
    /// Fully reviewed units with a scored first answer.
    pub reviewed: u64,
    /// Units that needed a follow-up attempt after their first scored attempt.
    pub retried: u64,
    /// Units that missed initially and later ended accepted.
    pub rescued: u64,
    /// Units with complete token metering across all attempts.
    pub metered: u64,
    /// Retried units that are fully token-metered.
    pub metered_retries: u64,
    /// Total tokens spent before the first scored attempt (interruptions/environment).
    pub before_first_tokens: Option<u64>,
    /// Total tokens spent on the first scored attempt across metered units.
    pub first_tokens: Option<u64>,
    /// Total tokens spent on follow-up attempts across metered units.
    pub followup_tokens: Option<u64>,
    /// Integer-rounded mean follow-up tokens across retried metered units.
    pub mean_when_retried: Option<u64>,
    /// Integer-rounded mean follow-up tokens across all metered units.
    pub mean_followup: Option<u64>,
    /// Integer-rounded mean end-to-end tokens across all metered units.
    pub mean_path: Option<u64>,
}

/// Computes exact integer recovery costs over a selected set of task histories.
pub fn recovery_costs(groups: &[Vec<Attempt>], units: &[Vec<usize>]) -> RecoveryStats {
    let mut closed = 0u64;
    let mut retried = 0u64;
    let mut rescued = 0u64;
    let mut metered = 0u64;
    let mut metered_retries = 0u64;
    let mut before = 0u64;
    let mut initial = 0u64;
    let mut repairs = 0u64;

    for unit in units {
        let mut first_indices = Vec::with_capacity(unit.len());
        let mut all_ready = true;
        for &idx in unit {
            let Some(h) = groups.get(idx) else {
                all_ready = false;
                break;
            };
            let Some(pos) = h
                .iter()
                .position(|a| matches!(a.verdict, Some(v) if v.is_scored()))
            else {
                all_ready = false;
                break;
            };
            if h.iter().any(|a| a.state != AttemptState::Reviewed) {
                all_ready = false;
                break;
            }
            first_indices.push((idx, pos));
        }
        if !all_ready {
            continue;
        }
        closed = closed.saturating_add(1);
        let fu = first_indices.iter().any(|&(idx, pos)| {
            groups
                .get(idx)
                .is_some_and(|h| pos.saturating_add(1) < h.len())
        });
        if fu {
            retried = retried.saturating_add(1);
        }
        let missed_first = first_indices.iter().any(|&(idx, pos)| {
            groups
                .get(idx)
                .and_then(|h| h.get(pos))
                .is_some_and(|a| !accepted(a))
        });
        let all_accepted_end = first_indices
            .iter()
            .all(|&(idx, _)| groups.get(idx).and_then(|h| h.last()).is_some_and(accepted));
        if missed_first && all_accepted_end {
            rescued = rescued.saturating_add(1);
        }
        let all_metered = first_indices.iter().all(|&(idx, _)| {
            groups
                .get(idx)
                .is_some_and(|h| h.iter().all(|a| a.tokens.is_some()))
        });
        if !all_metered {
            continue;
        }
        metered = metered.saturating_add(1);
        if fu {
            metered_retries = metered_retries.saturating_add(1);
        }
        for (idx, pos) in first_indices {
            if let Some(h) = groups.get(idx) {
                for a in &h[..pos] {
                    before = before.saturating_add(a.tokens.map_or(0, |t| t.get()));
                }
                if let Some(s) = h.get(pos) {
                    initial = initial.saturating_add(s.tokens.map_or(0, |t| t.get()));
                }
                for a in &h[pos.saturating_add(1)..] {
                    repairs = repairs.saturating_add(a.tokens.map_or(0, |t| t.get()));
                }
            }
        }
    }

    let mean_when_retried = if metered_retries > 0 {
        Some(div_round_u64(repairs, metered_retries))
    } else {
        None
    };
    let mean_followup = if metered > 0 {
        Some(div_round_u64(repairs, metered))
    } else {
        None
    };
    let mean_path = if metered > 0 {
        Some(div_round_u64(
            before.saturating_add(initial).saturating_add(repairs),
            metered,
        ))
    } else {
        None
    };

    RecoveryStats {
        units: u64::try_from(units.len()).unwrap_or(u64::MAX),
        reviewed: closed,
        retried,
        rescued,
        metered,
        metered_retries,
        before_first_tokens: (metered > 0).then_some(before),
        first_tokens: (metered > 0).then_some(initial),
        followup_tokens: (metered > 0).then_some(repairs),
        mean_when_retried,
        mean_followup,
        mean_path,
    }
}

/// Optional filters passed to [`recommend`].
#[derive(Debug, Clone, Default)]
pub struct RecommendQuery<'a> {
    /// Operation filter (when known).
    pub operation: Option<&'a str>,
    /// Role filter (when known).
    pub role: Option<&'a str>,
    /// Sources filter (when known).
    pub sources: Option<&'a str>,
    /// Risk level (`low` excludes `high` history; `high` forces manual hold).
    pub risk: Option<&'a str>,
    /// Profile filter (e.g., `"provider-defaults"`).
    pub profile: Option<&'a str>,
    /// Remaining token allowance cap (optional).
    pub remaining_tokens: Option<u64>,
    /// Capacity percentage remaining (`<= 5` triggers `"capacity reserve"` hold).
    pub capacity: Option<u8>,
}

/// One candidate `(model, effort)` setting evaluated by `shadow-3`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingCandidate {
    /// Normalized model name.
    pub model: String,
    /// Normalized effort level.
    pub effort: String,
    /// Grouped independent starts.
    pub starts: u64,
    /// Raw task starts before grouping.
    pub task_starts: u64,
    /// Excluded tasks to preserve whole objectives.
    pub excluded_tasks: u64,
    /// Recovery cost breakdown.
    pub recovery: RecoveryStats,
    /// Accepted grouped units.
    pub accepted_units: u64,
    /// Passed first attempts across grouped units.
    pub passed: u64,
    /// Laplace pass estimate formatted as 3 decimals (`"0.778"`).
    pub estimated_pass: String,
    /// Tokens per accepted grouped unit (only when all attempts are metered and reviewed).
    pub tokens_per_accept: Option<u64>,
    /// Number of tasks missing requested class/profile labels.
    pub unknown_labels: u64,
    /// Hold reason preventing recommendation, or `None` when eligible.
    pub hold: Option<&'static str>,
}

/// Output of [`recommend`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecommendResult {
    /// Policy identifier (`"shadow-3"`).
    pub policy: &'static str,
    /// Best eligible setting, when all quality/sample/cost gates pass.
    pub recommendation: Option<SettingCandidate>,
    /// All evaluated candidates sorted deterministically.
    pub alternatives: Vec<SettingCandidate>,
    /// Top-level explanation string.
    pub reason: &'static str,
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
    let mut by_setting: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();

    for &idx in candidate_indices {
        let Some(h) = population.get(idx) else {
            continue;
        };
        let Some(first_ev) = h.first() else {
            continue;
        };
        let Some(s) = first_scored(h) else {
            continue;
        };
        if query.risk == Some("low") && first_ev.risk == Risk::High {
            continue;
        }
        if !matches_trait(
            query.operation,
            s.operation.as_deref().or(first_ev.operation.as_deref()),
        ) || !matches_trait(
            query.role,
            Some(s.role.as_str())
                .filter(|v| *v != "unknown")
                .or(Some(first_ev.role.as_str())),
        ) || !matches_trait(
            query.sources,
            Some(s.sources.as_str())
                .filter(|v| *v != "unknown")
                .or(Some(first_ev.sources.as_str())),
        ) || !matches_trait(
            query.profile,
            Some(s.profile.as_str())
                .filter(|v| *v != "unknown")
                .or(Some(first_ev.profile.as_str())),
        ) {
            continue;
        }
        let age_anchor = s.resolved_at_epoch.or(s.reviewed_epoch);
        if within_age(age_anchor, now_secs, MAX_AGE_SECS) != Some(true) {
            continue;
        }
        by_setting
            .entry((s.model.clone(), s.effort.clone()))
            .or_default()
            .push(idx);
    }

    let mut results: Vec<SettingCandidate> = Vec::new();
    for ((model, effort), cands) in by_setting {
        let cand_set: BTreeSet<usize> = cands.iter().copied().collect();
        let matched_indices = whole_groups(&cand_set, &pop_units);
        let excluded =
            u64::try_from(cands.len().saturating_sub(matched_indices.len())).unwrap_or(u64::MAX);
        let has_incomplete_sibling = cands.iter().any(|&idx| {
            population
                .get(idx)
                .and_then(|h| h.first())
                .is_some_and(|a| unfinished.contains(&a.attempt))
        });

        if matched_indices.is_empty() {
            results.push(SettingCandidate {
                model,
                effort,
                starts: 0,
                task_starts: 0,
                excluded_tasks: excluded,
                recovery: recovery_costs(population, &[]),
                accepted_units: 0,
                passed: 0,
                estimated_pass: "0.000".to_string(),
                tokens_per_accept: None,
                unknown_labels: 0,
                hold: Some(if has_incomplete_sibling {
                    "incomplete linked work"
                } else {
                    "partial objective"
                }),
            });
            continue;
        }

        let matched_histories: Vec<Vec<Attempt>> = matched_indices
            .iter()
            .filter_map(|&idx| population.get(idx).cloned())
            .collect();
        let mu = linked_units(&matched_histories);
        let rec = recovery_costs(&matched_histories, &mu);

        let mut grouped_starts = 0u64;
        let mut grouped_passes = 0u64;
        let mut accepted_units = 0u64;
        for u in &mu {
            let all_scored = u.iter().all(|&i| {
                matched_histories
                    .get(i)
                    .and_then(|h| first_scored(h))
                    .is_some()
            });
            if all_scored {
                grouped_starts = grouped_starts.saturating_add(1);
                if u.iter().all(|&i| {
                    matched_histories
                        .get(i)
                        .and_then(|h| first_scored(h))
                        .is_some_and(accepted)
                }) {
                    grouped_passes = grouped_passes.saturating_add(1);
                }
            }
            if u.iter().all(|&i| {
                matched_histories
                    .get(i)
                    .and_then(|h| h.last())
                    .is_some_and(accepted)
            }) {
                accepted_units = accepted_units.saturating_add(1);
            }
        }

        let task_starts = u64::try_from(
            matched_histories
                .iter()
                .filter(|h| first_scored(h).is_some())
                .count(),
        )
        .unwrap_or(u64::MAX);
        let mut critical_cnt = 0u64;
        let mut reopened_cnt = 0u64;
        let mut pending_cnt = 0u64;
        let mut total_attempts = 0u64;
        let mut metered_attempts = 0u64;
        let mut total_tokens = 0u64;
        let mut unknown_labels = 0u64;

        for h in &matched_histories {
            for a in h {
                total_attempts = total_attempts.saturating_add(1);
                if a.critical {
                    critical_cnt = critical_cnt.saturating_add(1);
                }
                if a.reopened {
                    reopened_cnt = reopened_cnt.saturating_add(1);
                }
                if a.state != AttemptState::Reviewed {
                    pending_cnt = pending_cnt.saturating_add(1);
                }
                if let Some(t) = a.tokens {
                    metered_attempts = metered_attempts.saturating_add(1);
                    total_tokens = total_tokens.saturating_add(t.get());
                }
            }
            if let (Some(f), Some(s)) = (h.first(), first_scored(h)) {
                let op_missing = is_wanted_unknown(
                    query.operation,
                    s.operation.as_deref().or(f.operation.as_deref()),
                );
                let role_missing = is_wanted_unknown(
                    query.role,
                    Some(s.role.as_str())
                        .filter(|v| *v != "unknown")
                        .or(Some(f.role.as_str())),
                );
                let src_missing = is_wanted_unknown(
                    query.sources,
                    Some(s.sources.as_str())
                        .filter(|v| *v != "unknown")
                        .or(Some(f.sources.as_str())),
                );
                let prof_missing = is_wanted_unknown(
                    query.profile,
                    Some(s.profile.as_str())
                        .filter(|v| *v != "unknown")
                        .or(Some(f.profile.as_str())),
                );
                if op_missing || role_missing || src_missing || prof_missing {
                    unknown_labels = unknown_labels.saturating_add(1);
                }
            }
        }

        let fc = if total_attempts > 0
            && metered_attempts == total_attempts
            && pending_cnt == 0
            && accepted_units > 0
        {
            Some(div_round_u64(total_tokens, accepted_units))
        } else {
            None
        };

        let hold = if query.risk == Some("high") {
            Some("manual decision")
        } else if critical_cnt > 0 {
            Some("critical error requires review")
        } else if reopened_cnt > 0 {
            Some("reopened task requires review")
        } else if has_incomplete_sibling {
            Some("incomplete linked work")
        } else if query.capacity.is_some_and(|c| c <= 5) {
            Some("capacity reserve")
        } else if model == "unknown" || effort == "unknown" || model.is_empty() || effort.is_empty()
        {
            Some("unknown setting")
        } else if grouped_starts < MIN_STARTS {
            Some("sparse evidence")
        } else if unknown_labels > 0 {
            Some("incomplete class labels")
        } else if fc.is_none() {
            Some("incomplete cost or review")
        } else if !laplace_meets_floor(grouped_passes, grouped_starts) {
            Some("below quality floor")
        } else if let (Some(rem), Some(cost)) = (query.remaining_tokens, fc)
            && cost > rem
        {
            Some("over allowance")
        } else {
            None
        };

        results.push(SettingCandidate {
            model,
            effort,
            starts: grouped_starts,
            task_starts,
            excluded_tasks: excluded,
            recovery: rec,
            accepted_units,
            passed: grouped_passes,
            estimated_pass: laplace_fixed3(grouped_passes, grouped_starts).to_decimal_string(),
            tokens_per_accept: fc,
            unknown_labels,
            hold,
        });
    }

    results.sort_by(|a, b| {
        (
            a.hold.is_some(),
            a.tokens_per_accept.unwrap_or(u64::MAX),
            Reverse(a.estimated_pass.as_str()),
            a.model.as_str(),
            a.effort.as_str(),
        )
            .cmp(&(
                b.hold.is_some(),
                b.tokens_per_accept.unwrap_or(u64::MAX),
                Reverse(b.estimated_pass.as_str()),
                b.model.as_str(),
                b.effort.as_str(),
            ))
    });

    let pick = results.first().filter(|r| r.hold.is_none()).cloned();
    let reason = if pick.is_some() {
        "lowest observed tokens through acceptance"
    } else if let Some(first) = results.first() {
        first.hold.unwrap_or("no comparable recent evidence")
    } else {
        "no comparable recent evidence"
    };

    RecommendResult {
        policy: POLICY,
        recommendation: pick,
        alternatives: results,
        reason,
    }
}

/// Scoped entry inside a [`CatalogBucket`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogScope {
    /// Raw starts recorded for this scope.
    pub starts: u64,
    /// First-pass count recorded for this scope.
    pub passes: u64,
    /// Recommended setting for this scope, if eligible.
    pub suggestion: Option<SettingCandidate>,
    /// Selection or hold reason.
    pub reason: String,
}

/// Bucket entry inside [`CatalogSnapshot`] keyed by `"{family}/{complexity}/{difficulty}"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogBucket {
    /// Raw non-comparison starts in this bucket.
    pub starts: u64,
    /// Accepted first passes in this bucket.
    pub passes: u64,
    /// Comparison answers in this bucket.
    pub comparisons: u64,
    /// Starts with both tokens and seconds measured.
    pub measured: u64,
    /// Bucket-level fallback recommendation, when eligible.
    pub suggestion: Option<SettingCandidate>,
    /// Selection or hold reason for the bucket.
    pub reason: String,
    /// Scoped recommendations keyed by `"{operation}/{role}/{sources}"`.
    pub scopes: BTreeMap<String, CatalogScope>,
}

/// Cross-project `catalog-v1.json` snapshot compatible with Entomatical and Entomatica.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogSnapshot {
    /// Schema version (`1`).
    pub version: u8,
    /// Latest event sequence included in this snapshot.
    pub through: i64,
    /// Active policy identifier (`"shadow-3"`).
    pub policy: &'static str,
    /// Pending compact research calls.
    pub pending: u64,
    /// Pending live unpaired submissions.
    pub pending_live: u64,
    /// Pending live submissions that have both tokens and seconds measured.
    pub pending_live_metered: u64,
    /// Bucket map keyed by `"family/complexity/difficulty"`.
    pub buckets: BTreeMap<String, CatalogBucket>,
}

/// Builds a [`CatalogSnapshot`] directly from projected events, matching `hub.py:catalog_snapshot`.
pub fn catalog_snapshot(
    events: &[EventRecord],
    now_secs: i64,
) -> Result<CatalogSnapshot, CoreError> {
    let Some(last_ev) = events.last() else {
        return Err(CoreError::InvalidState(
            "no scored history; sync ledgers before exporting catalog".to_string(),
        ));
    };
    let attempts = project_attempts(events)?;
    let pop = collect_histories(&attempts, false);
    let mut bucket_indices: BTreeMap<(String, u8, u8), Vec<usize>> = BTreeMap::new();
    for (idx, h) in pop.iter().enumerate() {
        if let Some(first) = h.first() {
            bucket_indices
                .entry((first.family.clone(), first.complexity, first.difficulty))
                .or_default()
                .push(idx);
        }
    }

    let mut buckets: BTreeMap<String, CatalogBucket> = BTreeMap::new();
    for a in &attempts {
        if a.is_call
            || is_holdout(a)
            || !matches!(a.verdict, Some(v) if v.is_scored())
            || !matches!(a.stage, Stage::Comparison | Stage::Start)
            || crate::types::Family::parse_str(&a.family).is_none()
        {
            continue;
        }
        let key = format!("{}/{}/{}", a.family, a.complexity, a.difficulty);
        let entry = buckets.entry(key).or_insert_with(|| CatalogBucket {
            starts: 0,
            passes: 0,
            comparisons: 0,
            measured: 0,
            suggestion: None,
            reason: "no comparable recent evidence".to_string(),
            scopes: BTreeMap::new(),
        });
        if a.stage == Stage::Comparison {
            entry.comparisons = entry.comparisons.saturating_add(1);
        } else {
            entry.starts = entry.starts.saturating_add(1);
            if accepted(a) {
                entry.passes = entry.passes.saturating_add(1);
            }
            if a.tokens.is_some() && a.duration.is_some() {
                entry.measured = entry.measured.saturating_add(1);
            }
        }
    }

    for ((family, c, d), indices) in bucket_indices {
        let key = format!("{family}/{c}/{d}");
        let Some(bucket) = buckets.get_mut(&key) else {
            continue;
        };
        let b_profiles: BTreeSet<&str> = indices
            .iter()
            .filter_map(|&idx| {
                let h = pop.get(idx)?;
                let s = first_scored(h)?;
                if within_age(
                    s.resolved_at_epoch.or(s.reviewed_epoch),
                    now_secs,
                    MAX_AGE_SECS,
                ) == Some(true)
                {
                    Some(s.profile.as_str())
                } else {
                    None
                }
            })
            .collect();
        let b_rec = if b_profiles.contains("provider-defaults") && b_profiles.len() > 1 {
            let isolated = recommend(
                &pop,
                &indices,
                &RecommendQuery {
                    profile: Some("provider-defaults"),
                    ..Default::default()
                },
                now_secs,
            );
            if isolated.recommendation.is_some() {
                isolated
            } else {
                recommend(&pop, &indices, &RecommendQuery::default(), now_secs)
            }
        } else {
            recommend(&pop, &indices, &RecommendQuery::default(), now_secs)
        };
        bucket.suggestion = b_rec.recommendation;
        bucket.reason = b_rec.reason.to_string();

        let mut scope_map: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for &idx in &indices {
            if let Some(h) = pop.get(idx)
                && let Some(st) = first_scored(h).or_else(|| h.first())
                && let Some(op) = st.operation.as_deref()
                && Operation::parse_str(op).is_some()
            {
                let sk = format!("{op}/{}/{}", st.role.as_str(), st.sources.as_str());
                scope_map.entry(sk).or_default().push(idx);
            }
        }

        for (sname, rows) in scope_map {
            let mut parts = sname.split('/');
            let (Some(op), Some(role), Some(src)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let recent_profiles: BTreeSet<&str> = rows
                .iter()
                .filter_map(|&idx| {
                    let h = pop.get(idx)?;
                    let s = first_scored(h)?;
                    if within_age(
                        s.resolved_at_epoch.or(s.reviewed_epoch),
                        now_secs,
                        MAX_AGE_SECS,
                    ) == Some(true)
                    {
                        Some(s.profile.as_str())
                    } else {
                        None
                    }
                })
                .collect();
            let recent_high_risk = rows.iter().any(|&idx| {
                pop.get(idx).is_some_and(|h| {
                    let s = first_scored(h);
                    s.is_some_and(|x| {
                        within_age(
                            x.resolved_at_epoch.or(x.reviewed_epoch),
                            now_secs,
                            MAX_AGE_SECS,
                        ) == Some(true)
                    }) && h.first().is_some_and(|f| f.risk == Risk::High)
                })
            });
            let (pick, reason) = if role == "unknown"
                || src == "unknown"
                || (!recent_profiles.is_empty() && recent_profiles.contains("unknown"))
            {
                (None, "incomplete class labels".to_string())
            } else if recent_profiles.is_empty() {
                (None, "no comparable recent evidence".to_string())
            } else if recent_high_risk {
                (None, "manual decision".to_string())
            } else if recent_profiles.len() > 1 {
                if recent_profiles.contains("provider-defaults") {
                    let r = recommend(
                        &pop,
                        &rows,
                        &RecommendQuery {
                            operation: Some(op),
                            role: Some(role),
                            sources: Some(src),
                            profile: Some("provider-defaults"),
                            ..Default::default()
                        },
                        now_secs,
                    );
                    (r.recommendation, r.reason.to_string())
                } else {
                    (None, "mixed profiles".to_string())
                }
            } else {
                let r = recommend(
                    &pop,
                    &rows,
                    &RecommendQuery {
                        operation: Some(op),
                        role: Some(role),
                        sources: Some(src),
                        ..Default::default()
                    },
                    now_secs,
                );
                (r.recommendation, r.reason.to_string())
            };

            let mut s_starts = 0u64;
            let mut s_passes = 0u64;
            for &idx in &rows {
                if let Some(h) = pop.get(idx)
                    && let Some(s) = first_scored(h)
                {
                    s_starts = s_starts.saturating_add(1);
                    if accepted(s) {
                        s_passes = s_passes.saturating_add(1);
                    }
                }
            }
            bucket.scopes.insert(
                sname,
                CatalogScope {
                    starts: s_starts,
                    passes: s_passes,
                    suggestion: pick,
                    reason,
                },
            );
        }
    }

    let pend_live = pending_live(&attempts);
    let pend_research = u64::try_from(
        attempts
            .iter()
            .filter(|a| a.is_call && a.state == AttemptState::Pending)
            .count(),
    )
    .unwrap_or(u64::MAX);
    let pend_live_metered = u64::try_from(
        pend_live
            .iter()
            .filter(|a| a.tokens.is_some() && a.duration.is_some())
            .count(),
    )
    .unwrap_or(u64::MAX);

    Ok(CatalogSnapshot {
        version: 1,
        through: last_ev.seq.get(),
        policy: POLICY,
        pending: pend_research,
        pending_live: u64::try_from(pend_live.len()).unwrap_or(u64::MAX),
        pending_live_metered: pend_live_metered,
        buckets,
    })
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

fn matches_trait(wanted: Option<&str>, actual: Option<&str>) -> bool {
    match wanted {
        None | Some("") | Some("unknown") => true,
        Some(w) => match actual {
            None | Some("") | Some("unknown") => true,
            Some(a) => a == w,
        },
    }
}

fn is_wanted_unknown(wanted: Option<&str>, actual: Option<&str>) -> bool {
    match wanted {
        None | Some("") | Some("unknown") => false,
        Some(_) => matches!(actual, None | Some("") | Some("unknown")),
    }
}

const fn div_round_u64(num: u64, den: u64) -> u64 {
    let Some(q) = num.checked_div(den) else {
        return 0;
    };
    let Some(r) = num.checked_rem(den) else {
        return 0;
    };
    if (r as u128).saturating_mul(2) >= den as u128 {
        q.saturating_add(1)
    } else {
        q
    }
}
