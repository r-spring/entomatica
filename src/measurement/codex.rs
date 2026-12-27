//! Codex's rollout lines. `token_usage_record` has one response's own usage, so it is preferred.
//! Older versions only have `token_count`, a running total that is sent again and can be reset.
//!
//! Field names and their meaning: openai/codex at 2a755237, codex-rs/protocol/src/protocol.rs.

use super::fact::{count, owned, text, Dropped, End, Fact, Scope, Usage, Wait};
use super::metric::{moved, Counts, Metric, Reason};
use super::time::{written_ms, Span};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub(super) const WORDS: &[&str] = &[
    "token_usage_record", "token_count", "turn_context", "session_meta", "task_started",
    "turn_started", "task_complete", "turn_complete", "turn_aborted", "raw_response_completed",
    "_call", "SubAgentActivity",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Raw {
    input: u64,
    cached: u64,
    written: Option<u64>,
    output: u64,
    reasoning: Option<u64>,
    total: u64,
}

impl Raw {
    /// Where the running total of a new thread begins.
    const ZERO: Self = Self { input: 0, cached: 0, written: Some(0), output: 0, reasoning: Some(0), total: 0 };

    fn read(object: &Value) -> Option<Self> {
        Some(Self {
            input: count(object, "input_tokens")?,
            cached: count(object, "cached_input_tokens")?,
            written: count(object, "cache_write_input_tokens"),
            output: count(object, "output_tokens")?,
            reasoning: count(object, "reasoning_output_tokens"),
            total: count(object, "total_tokens")?,
        })
    }

    fn since(&self, before: &Self) -> Option<Self> {
        let part = |now: Option<u64>, then: Option<u64>| match (now, then) {
            (Some(now), Some(then)) => moved(then, now).map(Some),
            _ => Some(None),
        };
        Some(Self {
            input: moved(before.input, self.input)?,
            cached: moved(before.cached, self.cached)?,
            written: part(self.written, before.written)?,
            output: moved(before.output, self.output)?,
            reasoning: part(self.reasoning, before.reasoning)?,
            total: moved(before.total, self.total)?,
        })
    }

    fn counts(&self, is_reported: bool) -> Option<Counts> {
        let known = if is_reported { Metric::tokens } else { Metric::derived_tokens };
        let optional = |value: Option<u64>| value.map_or(Metric::no_tokens(Reason::Unsupported), known);
        let counts = Counts {
            input: known(self.input),
            cache_read: known(self.cached),
            cache_write: optional(self.written),
            output: known(self.output),
            reasoning: optional(self.reasoning),
        };
        (counts.is_consistent() && counts.total() == Some(self.total)).then_some(counts)
    }
}

pub(super) struct Codex {
    /// The only thread whose lines count. A copied fork repeats its parent's.
    thread: Option<String>,
    turn: Option<String>,
    model: Option<String>,
    has_records: bool,
    /// The last running total, or none before a baseline.
    total: Option<Raw>,
    /// The thread's own total before its first counted response, and the sum since.
    base: Option<u64>,
    summed: u64,
    seen: HashSet<String>,
    tools: HashMap<String, u64>,
}

impl Codex {
    /// `is_whole` says that the file is read from its first line.
    pub(super) fn new(thread: Option<String>, is_whole: bool) -> Self {
        Self {
            thread,
            turn: None,
            model: None,
            has_records: false,
            total: is_whole.then_some(Raw::ZERO),
            base: None,
            summed: 0,
            seen: HashSet::new(),
            tools: HashMap::new(),
        }
    }

    pub(super) fn rebase(&mut self) {
        (self.total, self.base, self.summed) = (None, None, 0);
        self.tools.clear();
    }

    pub(super) fn line(&mut self, line: &Value, out: &mut Vec<Fact>) {
        let at = text(line, "timestamp").and_then(written_ms);
        let Some(payload) = line.get("payload") else { return };
        match text(line, "type") {
            Some("session_meta") => self.session(payload, out),
            Some("turn_context") => {
                self.turn = owned(payload, "turn_id").or(self.turn.take());
                self.model = owned(payload, "model");
                out.push(Fact::Config { model: self.model.clone(), effort: owned(payload, "effort") });
            }
            Some("token_usage_record") => self.record(payload, out),
            Some("event_msg") => self.event(payload, at, out),
            Some("response_item") => self.tool(payload, at, out),
            _ => {}
        }
    }

    fn session(&mut self, payload: &Value, out: &mut Vec<Fact>) {
        let id = owned(payload, "id");
        if self.thread.is_none() {
            self.thread = id.clone();
        }
        // A copied fork can have its parent's header too.
        if id != self.thread {
            return;
        }
        if let Some(version) = owned(payload, "cli_version") {
            out.push(Fact::Version(version));
        }
        // An inherited history can begin with the parent's running total.
        let is_inherited = ["forked_from_id", "history_base", "parent_thread_id"]
            .iter()
            .any(|name| payload.get(name).is_some_and(|value| !value.is_null()))
            || payload.pointer("/source/subagent").is_some();
        if is_inherited {
            self.total = None;
        }
    }

    fn event(&mut self, payload: &Value, at: Option<u64>, out: &mut Vec<Fact>) {
        let key = owned(payload, "turn_id");
        match text(payload, "type") {
            Some("task_started" | "turn_started") => {
                let Some(key) = key else { return out.push(Fact::Dropped(Dropped::NoIdentity)) };
                self.turn = Some(key.clone());
                out.push(Fact::TurnStart { key, at });
            }
            Some(kind @ ("task_complete" | "turn_complete" | "turn_aborted")) => out.push(Fact::TurnEnd {
                key,
                end: if kind == "turn_aborted" { End::Aborted } else { End::Completed },
                at,
                wall_ms: count(payload, "duration_ms"),
                first_output_ms: count(payload, "time_to_first_token_ms"),
            }),
            Some("token_count") => self.running_total(payload, out),
            Some("raw_response_completed") => side_call(payload, out),
            Some("item_completed") => {
                let child = payload.get("item").filter(|item| text(item, "type") == Some("SubAgentActivity"));
                if let Some(key) = child.and_then(|item| owned(item, "agent_thread_id")) {
                    out.push(Fact::Child { key, is_included: false });
                }
            }
            _ => {}
        }
    }

    fn record(&mut self, payload: &Value, out: &mut Vec<Fact>) {
        let thread = owned(payload, "thread_id");
        if thread.is_none() || (self.thread.is_some() && thread != self.thread) {
            return out.push(Fact::Dropped(Dropped::Foreign));
        }
        let Some(key) = owned(payload, "response_id") else {
            return out.push(Fact::Dropped(Dropped::NoIdentity));
        };
        let raw = payload.get("usage").and_then(Raw::read);
        let Some(raw) = raw else { return out.push(Fact::Dropped(Dropped::Malformed)) };
        let Some(counts) = raw.counts(true) else {
            return out.push(Fact::Dropped(Dropped::Inconsistent));
        };
        self.has_records = true;
        if self.seen.insert(key.clone()) {
            self.reconcile(raw.total, payload.pointer("/thread_token_usage/total_tokens").and_then(Value::as_u64), out);
        }
        out.push(Fact::Usage(Usage {
            key,
            scope: Scope::Call,
            turn: owned(payload, "turn_id").or_else(|| self.turn.clone()),
            model: owned(payload, "model").or_else(|| self.model.clone()),
            counts,
            calls: Some(1),
            is_side: false,
        }));
    }

    fn reconcile(&mut self, used: u64, thread_total: Option<u64>, out: &mut Vec<Fact>) {
        let Some(thread_total) = thread_total else { return };
        self.summed = self.summed.saturating_add(used);
        let base = match self.base {
            Some(base) => base,
            None => match moved(used, thread_total) {
                Some(base) => *self.base.insert(base),
                None => return out.push(Fact::Dropped(Dropped::Inconsistent)),
            },
        };
        match moved(base, thread_total) {
            Some(reported) => out.push(Fact::Reconcile { reported, summed: self.summed }),
            None => {
                (self.base, self.summed) = (None, 0);
                out.push(Fact::Gap(Reason::Reset));
            }
        }
    }

    /// Only for versions without a record per response.
    fn running_total(&mut self, payload: &Value, out: &mut Vec<Fact>) {
        let info = payload.get("info").filter(|info| !info.is_null());
        let (Some(info), false) = (info, self.has_records) else { return };
        let Some(now) = info.get("total_token_usage").and_then(Raw::read) else {
            return out.push(Fact::Dropped(Dropped::Malformed));
        };
        let Some(before) = self.total.replace(now) else {
            return out.push(Fact::Gap(Reason::BaselineMissing));
        };
        if now == before {
            return;
        }
        let Some(delta) = now.since(&before) else { return out.push(Fact::Gap(Reason::Reset)) };
        let is_last = info.get("last_token_usage").and_then(Raw::read) == Some(delta);
        let Some(counts) = delta.counts(is_last) else {
            return out.push(Fact::Dropped(Dropped::Inconsistent));
        };
        out.push(Fact::Usage(Usage {
            // The running total names the reading, so a replay gives the same identity.
            key: format!("total-{}-{}-{}", now.input, now.output, now.total),
            scope: if is_last { Scope::Call } else { Scope::Interval },
            turn: self.turn.clone(),
            model: self.model.clone(),
            counts,
            calls: is_last.then_some(1),
            is_side: false,
        }));
    }

    fn tool(&mut self, payload: &Value, at: Option<u64>, out: &mut Vec<Fact>) {
        let (Some(kind), Some(id), Some(at)) = (text(payload, "type"), text(payload, "call_id"), at) else { return };
        if kind.ends_with("_call") {
            self.tools.insert(id.to_owned(), at);
        } else if kind.ends_with("_call_output") {
            if let Some(span) = self.tools.remove(id).and_then(|start| Span::new(start, at)) {
                out.push(Fact::Wait(Wait::Tool, span));
            }
        }
    }
}

/// An automatic approval review. The thread's own totals leave it out.
fn side_call(payload: &Value, out: &mut Vec<Fact>) {
    let Some(review) = payload.get("guardian").filter(|value| value.is_object()) else { return };
    let counts = payload.get("token_usage").and_then(Raw::read).and_then(|raw| raw.counts(true));
    let (Some(key), Some(counts)) = (owned(payload, "response_id"), counts) else {
        return out.push(Fact::Dropped(Dropped::Malformed));
    };
    out.push(Fact::Usage(Usage {
        key,
        scope: Scope::Call,
        turn: owned(review, "parent_turn_id"),
        model: owned(review, "model"),
        counts,
        calls: Some(1),
        is_side: true,
    }));
}
