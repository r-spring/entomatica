//! Grok's two metadata files beside a session. `usage.json` is rewritten whole, with one row per
//! turn. `events.jsonl` has times and no text. Neither has a row per call.
//!
//! Field names and their meaning: the public Grok Build 1.0.45 source. Input includes both kinds
//! of cache use, output includes reasoning, and a parent's rows include its subagents.

use super::fact::{count, owned, text, Dropped, End, Fact, Scope, Usage, Wait};
use super::metric::{moved, Counts, Metric, Reason};
use super::time::{written_ms, Span};
use serde_json::Value;
use std::collections::BTreeSet;

pub(super) const WORDS: &[&str] =
    &["turn_started", "turn_ended", "first_token", "tool_completed", "permission_resolved", "phase_changed"];

const COUNTERS: [&str; 5] =
    ["inputTokens", "cachedReadTokens", "cacheCreationTokens", "outputTokens", "reasoningTokens"];

type Raw = [Option<u64>; 5];

pub(super) struct Grok {
    has_baseline: bool,
    /// Rows from before the baseline.
    earlier: BTreeSet<u64>,
    /// The session's totals at the baseline.
    base: Option<Raw>,
    is_incomplete: bool,
    started: u64,
    turn: Option<(String, Option<u64>)>,
    first_output: Option<u64>,
    reasoning_since: Option<u64>,
}

impl Grok {
    /// `is_whole` says that the session began under measurement, so that all of it counts.
    pub(super) fn new(is_whole: bool) -> Self {
        Self {
            has_baseline: is_whole,
            earlier: BTreeSet::new(),
            base: is_whole.then_some([Some(0); 5]),
            is_incomplete: false,
            started: 0,
            turn: None,
            first_output: None,
            reasoning_since: None,
        }
    }

    pub(super) fn rebase(&mut self) {
        *self = Self { started: self.started, ..Self::new(false) };
    }

    // ---- usage.json

    pub(super) fn usage(&mut self, file: &Value, out: &mut Vec<Fact>) {
        let Some(session) = file.get("session").filter(|value| value.is_object()) else {
            return out.push(Fact::Dropped(Dropped::Malformed));
        };
        let rows = file.get("turns").and_then(Value::as_array);
        let totals = read(session);
        if !self.has_baseline {
            self.has_baseline = true;
            self.earlier = rows.into_iter().flatten().filter_map(|row| count(row, "turnNumber")).collect();
            self.base = Some(totals);
            return out.push(Fact::Gap(Reason::BaselineMissing));
        }
        if session.get("usageIsIncomplete").and_then(Value::as_bool) == Some(true) && !self.is_incomplete {
            self.is_incomplete = true;
            out.push(Fact::Gap(Reason::Gap));
        }
        let Some(rows) = rows else { return self.session_only(session, totals, out) };
        let mut summed = Some(0u64);
        for row in rows {
            let Some(number) = count(row, "turnNumber") else {
                out.push(Fact::Dropped(Dropped::NoIdentity));
                summed = None;
                continue;
            };
            if self.earlier.contains(&number) {
                continue;
            }
            let Some(counts) = to_counts(read(row), true) else {
                out.push(Fact::Dropped(Dropped::Inconsistent));
                summed = None;
                continue;
            };
            summed = summed.zip(counts.total()).and_then(|(sum, total)| sum.checked_add(total));
            out.push(interval(format!("turn-{number}"), row, counts));
        }
        let reported = self.base.and_then(|base| since(totals, base)).and_then(|delta| delta[0]?.checked_add(delta[3]?));
        if let (Some(reported), Some(summed)) = (reported, summed) {
            out.push(Fact::Reconcile { reported, summed });
        }
    }

    /// An older file without rows. All since the baseline is one interval.
    fn session_only(&mut self, session: &Value, totals: Raw, out: &mut Vec<Fact>) {
        let Some(base) = self.base else { return };
        let Some(delta) = since(totals, base) else {
            self.base = Some(totals);
            return out.push(Fact::Gap(Reason::Reset));
        };
        match to_counts(delta, false) {
            Some(counts) if delta.iter().flatten().any(|value| *value > 0) => {
                out.push(interval("session".to_owned(), session, counts));
            }
            Some(_) => {}
            None => out.push(Fact::Dropped(Dropped::Inconsistent)),
        }
    }

    // ---- events.jsonl

    pub(super) fn line(&mut self, line: &Value, out: &mut Vec<Fact>) {
        let at = text(line, "ts").and_then(written_ms);
        let span = |name| at.zip(count(line, name)).and_then(|(end, length)| Span::ending(end, length));
        match text(line, "type") {
            Some("turn_started") => {
                self.started += 1;
                let session = text(line, "session_id").unwrap_or_default();
                let key = format!("{session}-event-{}-{}", self.started, at.unwrap_or_default());
                self.turn = Some((key.clone(), at));
                (self.first_output, self.reasoning_since) = (None, None);
                out.push(Fact::Config { model: owned(line, "model_id"), effort: None });
                out.push(Fact::TurnStart { key, at });
            }
            Some("first_token") => self.first_output = self.first_output.or(at),
            Some("permission_resolved") => out.extend(span("wait_ms").map(|span| Fact::Wait(Wait::User, span))),
            Some("tool_completed") => out.extend(span("duration_ms").map(|span| Fact::Wait(Wait::Tool, span))),
            Some("phase_changed") => {
                self.end_reasoning(at, out);
                if text(line, "phase") == Some("streaming_reasoning") {
                    self.reasoning_since = at;
                }
            }
            Some("turn_ended") => self.end_turn(line, at, out),
            _ => {}
        }
    }

    fn end_reasoning(&mut self, at: Option<u64>, out: &mut Vec<Fact>) {
        let span = self.reasoning_since.take().zip(at).and_then(|(start, end)| Span::new(start, end));
        out.extend(span.map(Fact::Reasoning));
    }

    fn end_turn(&mut self, line: &Value, at: Option<u64>, out: &mut Vec<Fact>) {
        // An interrupted turn is closed when the session is opened again, so its time means nothing.
        let outcome = text(line, "outcome");
        let at = at.filter(|_| outcome != Some("interrupted"));
        self.end_reasoning(at, out);
        let Some((key, start)) = self.turn.take() else { return };
        out.push(Fact::TurnEnd {
            key: Some(key),
            end: match outcome {
                Some("completed") => End::Completed,
                Some("cancelled" | "interrupted") => End::Aborted,
                Some("error") => End::Failed,
                _ => End::Unstated,
            },
            at,
            wall_ms: None,
            first_output_ms: self.first_output.take().zip(start).and_then(|(first, start)| moved(start, first)),
        });
    }
}

fn read(object: &Value) -> Raw {
    COUNTERS.map(|name| count(object, name))
}

/// None if any counter went back. A counter that either reading lacks stays unknown.
fn since(now: Raw, before: Raw) -> Option<Raw> {
    let mut delta = [None; 5];
    for (index, part) in delta.iter_mut().enumerate() {
        if let (Some(before), Some(now)) = (before[index], now[index]) {
            *part = Some(moved(before, now)?);
        }
    }
    Some(delta)
}

fn to_counts(raw: Raw, is_reported: bool) -> Option<Counts> {
    let known = if is_reported { Metric::tokens } else { Metric::derived_tokens };
    let [input, cache_read, cache_write, output, reasoning] =
        raw.map(|value| value.map_or(Metric::no_tokens(Reason::AbsentMarker), known));
    let counts = Counts { input, cache_read, cache_write, output, reasoning };
    counts.is_consistent().then_some(counts)
}

/// The main model of a row is only its most used one, so it is named only if it is the only one.
fn interval(key: String, row: &Value, counts: Counts) -> Fact {
    let models = row.get("modelUsage").and_then(Value::as_object);
    let model = models.filter(|models| models.len() == 1).and_then(|models| models.keys().next().cloned());
    Fact::Usage(Usage {
        turn: Some(format!("usage-{key}")),
        key,
        scope: Scope::Interval,
        model,
        counts,
        calls: count(row, "modelCalls"),
        is_side: false,
    })
}
