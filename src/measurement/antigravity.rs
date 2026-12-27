//! Antigravity's transcript lines, one per step. The format is undocumented. Nothing in it names a
//! call, a version or a reasoning count.
//!
//! No public Google document says whether `input_tokens` includes `cache_read_tokens`. A step whose
//! cache read is larger than its input shows that it does not. Until a session has shown that, the
//! whole input of a step with a cache read is unknown.

use super::fact::{count, owned, text, Dropped, Fact, Scope, Usage};
use super::metric::{Counts, Metric, Reason};
use super::time::written_ms;
use serde_json::Value;

pub(super) const WORDS: &[&str] = &["\"input_tokens\"", "\"output_tokens\"", "USER_INPUT", "invoke_subagent"];

struct Step {
    key: String,
    turn: Option<String>,
    model: Option<String>,
    input: u64,
    cache_read: u64,
    output: u64,
}

#[derive(Default)]
pub(super) struct Antigravity {
    turn: Option<String>,
    is_input_exclusive: bool,
    /// Steps that wait for a sign of what their input means.
    unsettled: Vec<Step>,
}

impl Antigravity {
    pub(super) fn rebase(&mut self) {
        self.unsettled.clear();
    }

    pub(super) fn line(&mut self, line: &Value, out: &mut Vec<Fact>) {
        // Two workers can use the same index for different steps, so the time is part of its identity.
        let index = count(line, "step_index");
        let written = text(line, "created_at");
        let key = index.zip(written).map(|(index, written)| format!("{index}@{written}"));
        if text(line, "type") == Some("USER_INPUT") {
            let Some(key) = key else { return out.push(Fact::Dropped(Dropped::NoIdentity)) };
            self.turn = Some(key.clone());
            return out.push(Fact::TurnStart { key, at: written.and_then(written_ms) });
        }
        let calls = line.get("tool_calls").and_then(Value::as_array).into_iter().flatten();
        let children = calls.filter(|call| text(call, "name") == Some("invoke_subagent")).count();
        for child in 0..children {
            let key = format!("{}#{child}", key.as_deref().unwrap_or("step"));
            out.push(Fact::Child { key, is_included: false });
        }
        if line.get("input_tokens").is_none() && line.get("output_tokens").is_none() {
            return;
        }
        let Some(key) = key else { return out.push(Fact::Dropped(Dropped::NoIdentity)) };
        let (Some(input), Some(output)) = (count(line, "input_tokens"), count(line, "output_tokens")) else {
            return out.push(Fact::Dropped(Dropped::Malformed));
        };
        let (turn, model) = (self.turn.clone(), owned(line, "model"));
        let Some(cache_read) = count(line, "cache_read_tokens") else {
            let absent = Metric::no_tokens(Reason::AbsentMarker);
            return out.push(usage(key, turn, model, absent, absent, output));
        };
        let step = Step { key, turn, model, input, cache_read, output };
        self.is_input_exclusive |= cache_read > input;
        if self.is_input_exclusive {
            for step in self.unsettled.drain(..) {
                out.push(step.settled());
            }
            out.push(step.settled());
        } else if cache_read == 0 {
            out.push(usage(step.key, step.turn, step.model, Metric::tokens(input), Metric::tokens(0), output));
        } else {
            let (whole, read) = (Metric::no_tokens(Reason::Unsupported), Metric::tokens(cache_read));
            out.push(usage(step.key.clone(), step.turn.clone(), step.model.clone(), whole, read, output));
            self.unsettled.retain(|other| other.key != step.key);
            self.unsettled.push(step);
        }
    }
}

impl Step {
    fn settled(self) -> Fact {
        let whole = self.input.checked_add(self.cache_read);
        let whole = whole.map_or(Metric::no_tokens(Reason::ParseError), Metric::derived_tokens);
        usage(self.key, self.turn, self.model, whole, Metric::tokens(self.cache_read), self.output)
    }
}

fn usage(key: String, turn: Option<String>, model: Option<String>, input: Metric, cache_read: Metric, output: u64) -> Fact {
    let none = Metric::no_tokens(Reason::Unsupported);
    let counts = Counts { input, cache_read, cache_write: none, output: Metric::tokens(output), reasoning: none };
    Fact::Usage(Usage { key, scope: Scope::Step, turn, model, counts, calls: None, is_side: false })
}
