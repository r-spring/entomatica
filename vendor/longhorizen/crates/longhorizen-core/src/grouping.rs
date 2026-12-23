//! Pure iterative union-find linking related tasks by `objective` or `input_digest`.

use std::collections::{BTreeMap, BTreeSet};

use crate::ledger::{Attempt, first_scored};
use crate::types::{AttemptState, EventSeq};

fn is_known(val: Option<&str>) -> Option<&str> {
    match val {
        Some(s) if !s.is_empty() && s != "unknown" => Some(s),
        _ => None,
    }
}

fn find_root(roots: &mut [usize], mut i: usize) -> usize {
    while roots[i] != i {
        let next = roots[i];
        roots[i] = roots[next];
        i = next;
    }
    i
}

/// Groups task-history indices into connected components sharing a known `objective` or `input_digest`.
pub fn linked_units(groups: &[Vec<Attempt>]) -> Vec<Vec<usize>> {
    let mut roots: Vec<usize> = (0..groups.len()).collect();
    let mut seen: BTreeMap<(&'static str, &str), usize> = BTreeMap::new();

    for (i, h) in groups.iter().enumerate() {
        let Some(first) = h.first() else {
            continue;
        };
        if let Some(obj) = is_known(first.objective.as_deref()) {
            let prev = *seen.entry(("objective", obj)).or_insert(i);
            let ri = find_root(&mut roots, i);
            let rp = find_root(&mut roots, prev);
            roots[ri] = rp;
        }
        if let Some(dig) = is_known(first.input_digest.as_deref()) {
            let prev = *seen.entry(("input_digest", dig)).or_insert(i);
            let ri = find_root(&mut roots, i);
            let rp = find_root(&mut roots, prev);
            roots[ri] = rp;
        }
    }

    let mut buckets: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..groups.len() {
        let r = find_root(&mut roots, i);
        buckets.entry(r).or_default().push(i);
    }
    buckets.into_values().collect()
}

/// Returns the opening attempt sequence IDs for tasks in multi-task units with unfinished siblings.
pub fn unfinished_siblings(groups: &[Vec<Attempt>], units: &[Vec<usize>]) -> BTreeSet<EventSeq> {
    let mut out = BTreeSet::new();
    for unit in units {
        if unit.len() <= 1 {
            continue;
        }
        let has_unfinished = unit.iter().any(|&idx| {
            let Some(h) = groups.get(idx) else {
                return true;
            };
            first_scored(h).is_none()
                || h.last()
                    .is_some_and(|last| last.state != AttemptState::Reviewed)
        });
        if has_unfinished {
            for &idx in unit {
                if let Some(first) = groups.get(idx).and_then(|h| h.first()) {
                    out.insert(first.attempt);
                }
            }
        }
    }
    out
}

/// Keeps only task indices belonging to units where every member is in `selected_indices`.
pub fn whole_groups(selected_indices: &BTreeSet<usize>, units: &[Vec<usize>]) -> Vec<usize> {
    let mut out = Vec::new();
    for unit in units {
        if !unit.is_empty() && unit.iter().all(|idx| selected_indices.contains(idx)) {
            out.extend_from_slice(unit);
        }
    }
    out
}

/// Excludes entire units that match any withheld `objective`, `input_digest`, or `source_group`.
pub fn separate(
    groups: &[Vec<Attempt>],
    withheld_objectives: &BTreeSet<&str>,
    withheld_digests: &BTreeSet<&str>,
    withheld_source_groups: &BTreeSet<&str>,
) -> Vec<usize> {
    if withheld_objectives.is_empty()
        && withheld_digests.is_empty()
        && withheld_source_groups.is_empty()
    {
        return (0..groups.len()).collect();
    }
    let units = linked_units(groups);
    let mut out = Vec::new();
    for unit in units {
        let tainted = unit.iter().any(|&idx| {
            let Some(first) = groups.get(idx).and_then(|h| h.first()) else {
                return false;
            };
            is_known(first.objective.as_deref()).is_some_and(|v| withheld_objectives.contains(v))
                || is_known(first.input_digest.as_deref())
                    .is_some_and(|v| withheld_digests.contains(v))
                || is_known(first.source_group.as_deref())
                    .is_some_and(|v| withheld_source_groups.contains(v))
        });
        if !tainted {
            out.extend(unit);
        }
    }
    out.sort_unstable();
    out
}
