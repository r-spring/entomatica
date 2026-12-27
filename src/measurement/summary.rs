//! What the records say together. A sum with an unknown part says so and is never shown as whole.

use super::fact::Scope;
use super::metric::{Counts, Metric, Reason, Tally};
use super::record::{Body, Interruption, Record, Verdict};
use super::time::{covered, Span};
use super::{Provider, ADAPTER_VERSION, NOT_COLLECTED, REGISTRY_VERSION, SCHEMA};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Readings are only ever added up within one of these.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct Group {
    provider: Option<Provider>,
    served_model: Option<String>,
    requested_effort: Option<String>,
    scope: Option<Scope>,
}

#[derive(Default)]
struct Root<'a> {
    tasks: BTreeSet<&'a str>,
    totals: Vec<Option<u64>>,
    fresh: Vec<Option<u64>>,
    spans: Vec<Option<Span>>,
    children: [u64; 3],
    gaps: u64,
}

fn counts(record: &Record) -> Option<Counts> {
    let Body::Usage(it) = &record.body else { return None };
    Some(Counts { input: it.input, cache_read: it.cache_read, cache_write: it.cache_write, output: it.output, reasoning: it.reasoning })
}

/// What had to be read anew. The input here always includes the cache.
fn fresh(counts: &Counts) -> Option<u64> {
    counts.input.value?.checked_sub(counts.cache_read.value?)?.checked_add(counts.output.value?)
}

fn word(value: impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(word)) => word,
        _ => "unknown".to_owned(),
    }
}

fn count(counts: &mut BTreeMap<String, u64>, value: impl Serialize) {
    *counts.entry(word(value)).or_default() += 1;
}

/// The newest revision of each record, in the order in which each first came.
fn newest(records: &[Record]) -> Vec<&Record> {
    let (mut places, mut newest) = (HashMap::new(), Vec::<&Record>::new());
    for record in records {
        let place = *places.entry(record.event_id.as_str()).or_insert_with(|| {
            newest.push(record);
            newest.len() - 1
        });
        if record.revision > newest[place].revision {
            newest[place] = record;
        }
    }
    newest
}

fn share(part: &Tally, whole: &Tally) -> Option<f64> {
    let (part, whole) = (part.value?, whole.value.filter(|whole| *whole > 0)?);
    Some((part as f64 / whole as f64 * 10_000.0).round() / 10_000.0)
}

pub(super) fn of(records: &[Record]) -> Value {
    let records = newest(records);
    let runs: HashMap<&str, Group> = records.iter().filter_map(|record| match &record.body {
        Body::Model(it) => Some((it.run_id.as_str(), Group {
            provider: Some(it.provider), served_model: it.served_model.clone(), requested_effort: it.requested_effort.clone(), scope: None,
        })),
        _ => None,
    }).collect();

    let mut groups: BTreeMap<Group, Vec<&Record>> = BTreeMap::new();
    let mut roots: BTreeMap<&str, Root> = BTreeMap::new();
    let mut missing: BTreeMap<&str, BTreeMap<String, u64>> = BTreeMap::new();
    let mut miss = |name, metric: &Metric| {
        if let Some(reason) = metric.reason {
            count(missing.entry(name).or_default(), reason);
        }
    };
    let (mut turns, mut turn_times) = (BTreeMap::new(), BTreeMap::<&str, Vec<Option<u64>>>::new());
    let (mut verdicts, mut interruptions) = (BTreeMap::new(), BTreeMap::new());
    let (mut interventions, mut gaps) = (BTreeMap::new(), BTreeMap::new());
    let (mut checks, mut corrections, mut agreement) = ([0u64; 2], 0, [0u64; 2]);
    let (mut versions, mut coverage) = (BTreeSet::new(), Vec::new());
    for record in &records {
        let root = roots.entry(&record.root_id).or_default();
        match &record.body {
            Body::Usage(it) => {
                let mut group = runs.get(it.run_id.as_str()).cloned()
                    .unwrap_or(Group { provider: None, served_model: None, requested_effort: None, scope: None });
                group.scope = record.scope;
                groups.entry(group).or_default().push(record);
                it.metrics().iter().for_each(|(name, metric)| miss(*name, metric));
                let counts = counts(record);
                root.totals.push(counts.and_then(|counts| counts.total()));
                root.fresh.push(counts.as_ref().and_then(fresh));
            }
            Body::Turn(it) => {
                count(&mut turns, it.end);
                for (name, metric) in it.metrics() {
                    miss(name, metric);
                    turn_times.entry(name).or_default().push(metric.value);
                }
            }
            Body::Run(it) => {
                miss("queued_ms", &it.queued_ms);
                root.spans.push(it.end_ms.and_then(|end| Span::new(it.start_ms, end)));
            }
            Body::Shape(_) => {
                root.tasks.insert(&record.task_id);
            }
            Body::Child(it) => root.children[if it.is_included { 0 } else if it.is_measured { 1 } else { 2 }] += 1,
            Body::Outcome(it) => {
                count(&mut verdicts, it.verdict);
                if it.interruption_class != Interruption::None {
                    count(&mut interruptions, it.interruption_class);
                }
                corrections += it.correction_count;
            }
            Body::Intervention(it) => count(&mut interventions, it.tag),
            Body::Check(it) => checks[usize::from(!it.has_passed)] += 1,
            Body::Total(it) => agreement[usize::from(it.reported != it.summed)] += 1,
            Body::Gap(it) => {
                count(&mut gaps, it.reason);
                root.gaps += 1;
            }
            Body::Version(it) => {
                versions.insert((it.provider, it.version, it.is_reviewed));
            }
            Body::Coverage(it) => coverage.push(it),
            Body::Lifecycle(_) | Body::Model(_) => {}
        }
    }

    let mut dropped = BTreeMap::new();
    for (why, number) in coverage.iter().flat_map(|it| &it.dropped) {
        *dropped.entry(word(why)).or_insert(0) += number;
    }
    let sum = |of: fn(&super::record::Coverage) -> u64| coverage.iter().map(|it| of(it)).sum::<u64>();
    let known_verdicts = verdicts.clone();
    let passed = |verdict| known_verdicts.get(&word(verdict)).copied().unwrap_or(0);
    json!({
        "kind": "entomatica-measurement",
        "schema": SCHEMA,
        "adapter_version": ADAPTER_VERSION,
        "registry_version": REGISTRY_VERSION,
        "coverage": {
            "measurements": coverage.len(),
            "cut_off": coverage.iter().filter(|it| !it.has_ended).count(),
            "pauses": sum(|it| it.pauses),
            // One measurement without the permission to count leaves the whole unknown.
            "eligible_starts": Tally::of(coverage.iter().map(|it| it.eligible_starts)),
            "observed_starts": sum(|it| it.observed_starts),
            "repeated_readings": sum(|it| it.repeated_readings),
            "unrecognized_labels": sum(|it| it.unrecognized_labels),
            "set_aside": dropped,
            "gaps": gaps,
        },
        "usage": groups.iter().map(|(group, records)| usage(group, records)).collect::<Vec<_>>(),
        "missing": missing,
        "tasks": roots.values().filter(|root| !root.tasks.is_empty()).map(Root::told).collect::<Vec<_>>(),
        "turns": {
            "by_end": turns,
            "times": turn_times.into_iter().map(|(name, values)| (name.to_owned(), json!(Tally::of(values)))).collect::<Map<_, _>>(),
        },
        "provider_totals": { "agree": agreement[0], "disagree": agreement[1] },
        "outcomes": {
            "verdicts": verdicts,
            "first_pass": passed(Verdict::Pass),
            "after_rework": passed(Verdict::PassAfterRework),
            "corrections": corrections,
            "checks_passed": checks[0],
            "checks_failed": checks[1],
            "interruptions": interruptions,
            "interventions": interventions,
        },
        "versions": versions.iter().map(|(provider, version, is_reviewed)| {
            json!({ "provider": provider, "version": version, "is_reviewed": is_reviewed })
        }).collect::<Vec<_>>(),
        "proxies": {
            "note": "Indirect signs, not measurements of difficulty or of reasoning.",
            "groups": groups.iter().filter_map(|(group, records)| proxies(group, records)).collect::<Vec<_>>(),
        },
        "not_collected": NOT_COLLECTED,
    })
}

fn tally(records: &[&Record], of: impl Fn(&Counts) -> Option<u64>) -> Tally {
    Tally::of(records.iter().filter_map(|record| counts(record)).map(|counts| of(&counts)))
}

fn usage(group: &Group, records: &[&Record]) -> Value {
    json!({
        "group": group,
        "readings": records.len(),
        "calls": Tally::of(records.iter().map(|record| record.calls)),
        "input": tally(records, |it| it.input.value),
        "cache_read": tally(records, |it| it.cache_read.value),
        "cache_write": tally(records, |it| it.cache_write.value),
        "output": tally(records, |it| it.output.value),
        "reasoning": tally(records, |it| it.reasoning.value),
        "non_reasoning_output": tally(records, |it| it.output.value?.checked_sub(it.reasoning.value?)),
        "total": tally(records, Counts::total),
        "fresh": tally(records, fresh),
    })
}

/// Only for real calls, since a step or an interval has no size of its own.
fn proxies(group: &Group, records: &[&Record]) -> Option<Value> {
    if group.scope != Some(Scope::Call) {
        return None;
    }
    let (mut last, mut growth) = (HashMap::new(), Vec::new());
    for record in records {
        let (Body::Usage(it), Some(input)) = (&record.body, counts(record).and_then(|counts| counts.input.value)) else { continue };
        if let Some(before) = last.insert(it.run_id.as_str(), input) {
            growth.push(input as f64 - before as f64);
        }
    }
    let input = tally(records, |it| it.input.value);
    let output = tally(records, |it| it.output.value);
    Some(json!({
        "group": group,
        "cache_reuse": share(&tally(records, |it| it.cache_read.value), &input),
        "reasoning_share": share(&tally(records, |it| it.reasoning.value), &output),
        "mean_input_growth_per_call": (!growth.is_empty()).then(|| (growth.iter().sum::<f64>() / growth.len() as f64).round()),
    }))
}

impl Root<'_> {
    /// One goal with all that served it. Two workers at once take the time of one, and the work of two.
    fn told(&self) -> Value {
        let spans: Vec<Span> = self.spans.iter().flatten().copied().collect();
        let is_over = !self.spans.is_empty() && spans.len() == self.spans.len();
        let (total, fresh) = (Tally::of(self.totals.iter().copied()), Tally::of(self.fresh.iter().copied()));
        let [included, measured, unmeasured] = self.children;
        let none = |value| if is_over { Metric::derived_ms(value) } else { Metric::no_ms(Reason::Interrupted) };
        json!({
            "tasks": self.tasks.len(),
            "total": total,
            "fresh": fresh,
            "elapsed_ms": none(Span::new(0, u64::MAX).map_or(0, |all| covered(&spans, all))).value,
            "worker_ms": none(spans.iter().map(Span::length).sum()).value,
            "subagents": { "inside_their_parent": included, "measured": measured, "not_measured": unmeasured },
            "gaps": self.gaps,
            // Only then may the task's use be compared with another's.
            "is_complete": is_over && total.value.is_some() && unmeasured == 0 && self.gaps == 0,
        })
    }
}

#[cfg(test)]
pub(super) fn time_of(spans: &[(u64, u64)]) -> (u64, u64) {
    let root = Root { spans: spans.iter().map(|(start, end)| Span::new(*start, *end)).collect(), ..Root::default() };
    let told = root.told();
    (told["elapsed_ms"].as_u64().unwrap_or(0), told["worker_ms"].as_u64().unwrap_or(0))
}
