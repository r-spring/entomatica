//! Pure iterative union-find linking related tasks by `objective` or `input_digest`.

use std::collections::{BTreeMap, BTreeSet};

use crate::longhorizen_core::ledger::{Attempt, first_scored};
use crate::longhorizen_core::types::{AttemptState, EventSeq};

fn known(val: Option<&str>) -> Option<&str> {
    val.filter(|s| !s.is_empty() && *s != "unknown")
}

fn find_root(roots: &mut [usize], mut i: usize) -> usize {
    while roots[i] != i {
        roots[i] = roots[roots[i]];
        i = roots[i];
    }
    i
}

/// Groups task-history indices into connected components sharing a known `objective` or `input_digest`.
pub fn linked_units(groups: &[Vec<Attempt>]) -> Vec<Vec<usize>> {
    let mut roots: Vec<usize> = (0..groups.len()).collect();
    let mut seen: BTreeMap<(u8, &str), usize> = BTreeMap::new();
    for (i, h) in groups.iter().enumerate() {
        let Some(first) = h.first() else { continue };
        for (tag, val) in [(0u8, first.objective.as_deref()), (1, first.input_digest.as_deref())] {
            if let Some(v) = known(val) {
                let prev = *seen.entry((tag, v)).or_insert(i);
                let (ri, rp) = (find_root(&mut roots, i), find_root(&mut roots, prev));
                roots[ri] = rp;
            }
        }
    }
    let mut buckets: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..groups.len() {
        buckets.entry(find_root(&mut roots, i)).or_default().push(i);
    }
    buckets.into_values().collect()
}

/// Returns the opening attempt sequence IDs for tasks in multi-task units with unfinished siblings.
pub fn unfinished_siblings(groups: &[Vec<Attempt>], units: &[Vec<usize>]) -> BTreeSet<EventSeq> {
    let mut out = BTreeSet::new();
    for unit in units.iter().filter(|u| u.len() > 1) {
        let unfinished = unit.iter().any(|&idx| {
            groups.get(idx).is_none_or(|h| {
                first_scored(h).is_none() || h.last().is_some_and(|l| l.state != AttemptState::Reviewed)
            })
        });
        if unfinished {
            out.extend(unit.iter().filter_map(|&idx| groups.get(idx)?.first().map(|a| a.attempt)));
        }
    }
    out
}

/// Keeps only task indices belonging to units where every member is in `selected_indices`.
pub fn whole_groups(selected_indices: &BTreeSet<usize>, units: &[Vec<usize>]) -> Vec<usize> {
    units
        .iter()
        .filter(|u| !u.is_empty() && u.iter().all(|idx| selected_indices.contains(idx)))
        .flatten()
        .copied()
        .collect()
}

/// Excludes entire units that match any withheld `objective`, `input_digest`, or `source_group`.
pub fn separate(
    groups: &[Vec<Attempt>],
    withheld_objectives: &BTreeSet<&str>,
    withheld_digests: &BTreeSet<&str>,
    withheld_source_groups: &BTreeSet<&str>,
) -> Vec<usize> {
    if withheld_objectives.is_empty() && withheld_digests.is_empty() && withheld_source_groups.is_empty() {
        return (0..groups.len()).collect();
    }
    let mut out: Vec<usize> = linked_units(groups)
        .into_iter()
        .filter(|unit| {
            !unit.iter().any(|&idx| {
                groups.get(idx).and_then(|h| h.first()).is_some_and(|f| {
                    known(f.objective.as_deref()).is_some_and(|v| withheld_objectives.contains(v))
                        || known(f.input_digest.as_deref()).is_some_and(|v| withheld_digests.contains(v))
                        || known(f.source_group.as_deref()).is_some_and(|v| withheld_source_groups.contains(v))
                })
            })
        })
        .flatten()
        .collect();
    out.sort_unstable();
    out
}
