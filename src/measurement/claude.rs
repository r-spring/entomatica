//! Claude Code's transcript lines. One response is written as several lines with the same message
//! ID, so the last line in the file replaces the ones before it.
//!
//! Input excludes both kinds of cache use, and output includes thinking:
//! platform.claude.com/docs/en/build-with-claude/prompt-caching. The line format itself is
//! undocumented and changes between versions.

use super::fact::{count, owned, text, Dropped, End, Fact, Scope, Usage, Wait};
use super::metric::{Counts, Metric, Reason};
use super::time::{written_ms, Span};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub(super) const WORDS: &[&str] = &["\"usage\"", "\"user\"", "turn_duration", "tool_use", "tool_result"];

pub(super) struct Claude {
    /// The file of one subagent, whose lines carry the parent's session.
    is_child: bool,
    version: Option<String>,
    turn: Option<String>,
    /// Messages with a stop reason. Without one, the output count can be a placeholder.
    finished: HashSet<String>,
    tools: HashMap<String, u64>,
}

impl Claude {
    pub(super) fn new(is_child: bool) -> Self {
        Self { is_child, version: None, turn: None, finished: HashSet::new(), tools: HashMap::new() }
    }

    pub(super) fn rebase(&mut self) {
        self.tools.clear();
    }

    pub(super) fn line(&mut self, line: &Value, out: &mut Vec<Fact>) {
        // A forked session repeats the lines of the one that it came from.
        if line.get("forkedFrom").is_some_and(Value::is_object) {
            if line.pointer("/message/usage").is_some() {
                out.push(Fact::Dropped(Dropped::Foreign));
            }
            return;
        }
        let is_sidechain = line.get("isSidechain").and_then(Value::as_bool).unwrap_or(false);
        if is_sidechain != self.is_child {
            return;
        }
        if let Some(version) = owned(line, "version").filter(|version| self.version.as_ref() != Some(version)) {
            self.version = Some(version.clone());
            out.push(Fact::Version(version));
        }
        let at = text(line, "timestamp").and_then(written_ms);
        match text(line, "type") {
            Some("assistant") => self.answer(line, at, out),
            Some("user") => self.user(line, at, out),
            Some("system") if text(line, "subtype") == Some("turn_duration") => out.push(Fact::TurnEnd {
                key: self.turn.take(),
                end: End::Completed,
                at,
                wall_ms: count(line, "durationMs"),
                first_output_ms: None,
            }),
            _ => {}
        }
    }

    fn answer(&mut self, line: &Value, at: Option<u64>, out: &mut Vec<Fact>) {
        let Some(message) = line.get("message") else { return };
        // A line that the program wrote itself is no call.
        let is_own = line.get("isApiErrorMessage").and_then(Value::as_bool).unwrap_or(false)
            || text(message, "model").is_some_and(|model| model.starts_with('<'));
        if is_own {
            return;
        }
        for block in blocks(message, "tool_use") {
            if let (Some(id), Some(at)) = (owned(block, "id"), at) {
                self.tools.entry(id).or_insert(at);
            }
        }
        let Some(usage) = message.get("usage").filter(|usage| usage.is_object()) else { return };
        let Some(key) = owned(message, "id") else { return out.push(Fact::Dropped(Dropped::NoIdentity)) };
        if text(message, "stop_reason").is_some() {
            self.finished.insert(key.clone());
        }
        let Some(counts) = self.counts(usage, self.finished.contains(&key)) else {
            return out.push(Fact::Dropped(Dropped::Malformed));
        };
        if !counts.is_consistent() {
            return out.push(Fact::Dropped(Dropped::Inconsistent));
        }
        out.push(Fact::Usage(Usage {
            key,
            scope: Scope::Call,
            turn: self.turn.clone(),
            model: owned(message, "model"),
            counts,
            calls: Some(1),
            is_side: false,
        }));
    }

    fn counts(&self, usage: &Value, is_finished: bool) -> Option<Counts> {
        let fresh = count(usage, "input_tokens")?;
        let output = count(usage, "output_tokens")?;
        let cache_read = Metric::reported(count(usage, "cache_read_input_tokens"), Reason::AbsentMarker);
        let mut cache_write = Metric::reported(count(usage, "cache_creation_input_tokens"), Reason::AbsentMarker);
        // Before 2.1.152 a write could be recorded as 0.
        if cache_write.value == Some(0) && !self.is_at_least(152) {
            cache_write = Metric::no_tokens(Reason::Unsupported);
        }
        let input = match (cache_read.value, cache_write.value) {
            (Some(read), Some(written)) => Metric::derived_tokens(fresh.checked_add(read)?.checked_add(written)?),
            _ => Metric::no_tokens(cache_read.reason.or(cache_write.reason).unwrap_or(Reason::AbsentMarker)),
        };
        // Early versions wrote the count of an answer that had only begun, for a subagent until 2.1.307.
        let is_final = self.is_at_least(if self.is_child { 307 } else { 98 });
        let output = match (is_final, is_finished) {
            (true, true) => Metric::tokens(output),
            (true, false) => Metric::no_tokens(Reason::AbsentMarker),
            (false, _) => Metric::no_tokens(Reason::Unsupported),
        };
        let thinking = usage.pointer("/output_tokens_details/thinking_tokens").and_then(Value::as_u64);
        Some(Counts { input, cache_read, cache_write, output, reasoning: Metric::reported(thinking, Reason::Unsupported) })
    }

    /// Whether the line's version is 2.1.`patch` or later. An unstated one is not.
    fn is_at_least(&self, patch: u32) -> bool {
        let version = self.version.as_deref().and_then(super::labels::version);
        version.is_some_and(|version| version >= (2, 1, patch))
    }

    fn user(&mut self, line: &Value, at: Option<u64>, out: &mut Vec<Fact>) {
        let Some(message) = line.get("message") else { return };
        let mut is_result = false;
        for block in blocks(message, "tool_result") {
            is_result = true;
            let start = text(block, "tool_use_id").and_then(|id| self.tools.remove(id));
            if let Some(span) = start.zip(at).and_then(|(start, at)| Span::new(start, at)) {
                out.push(Fact::Wait(Wait::Tool, span));
            }
        }
        if let Some(key) = line.pointer("/toolUseResult/agentId").and_then(Value::as_str) {
            // Its usage is in its own file, and the parent's lines leave it out.
            out.push(Fact::Child { key: key.to_owned(), is_included: false });
        }
        if is_result || line.get("isMeta").and_then(Value::as_bool).unwrap_or(false) {
            return;
        }
        if is_interruption(message) {
            out.push(Fact::TurnEnd { key: self.turn.take(), end: End::Aborted, at, wall_ms: None, first_output_ms: None });
        } else if let Some(key) = owned(line, "uuid") {
            self.turn = Some(key.clone());
            out.push(Fact::TurnStart { key, at });
        }
    }
}

fn blocks<'a>(message: &'a Value, kind: &'static str) -> impl Iterator<Item = &'a Value> {
    let content = message.get("content").and_then(Value::as_array);
    content.into_iter().flatten().filter(move |block| text(block, "type") == Some(kind))
}

/// The program marks an interruption with a fixed beginning. Nothing else of the text is looked at.
fn is_interruption(message: &Value) -> bool {
    let is_mark = |text: &str| text.trim_start().starts_with("[Request interrupted");
    match message.get("content") {
        Some(Value::String(content)) => is_mark(content),
        Some(Value::Array(_)) => blocks(message, "text").any(|block| text(block, "text").is_some_and(is_mark)),
        _ => false,
    }
}
