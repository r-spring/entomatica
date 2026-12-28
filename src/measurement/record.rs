//! What is kept, exported and summarised. Every identity is random and made for one measurement.
//! The first five topics have the fields of the shared contract. `host.*` never leaves the host's
//! own summary and export.

use super::fact::{Dropped, End, Scope};
use super::metric::{Metric, Reason, Unit};
use super::Provider;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub(super) task_id: String,
    pub(super) event_id: String,
    pub(super) revision: u64,
    /// The goal that all of its workers serve.
    pub(super) root_id: String,
    pub(super) worker_id: String,
    /// The adapter and its version, or `board`.
    pub(super) source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) scope: Option<Scope>,
    /// How many calls the reading covers, if the provider says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) calls: Option<u64>,
    pub(super) body: Body,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "topic", content = "record")]
pub(super) enum Body {
    #[serde(rename = "task.lifecycle")]
    Lifecycle(Lifecycle),
    #[serde(rename = "task.shape")]
    Shape(Shape),
    #[serde(rename = "run.model")]
    Model(Model),
    #[serde(rename = "turn.usage")]
    Usage(Box<Reading>),
    #[serde(rename = "task.outcome")]
    Outcome(Outcome),
    #[serde(rename = "host.turn")]
    Turn(Box<Turn>),
    #[serde(rename = "host.run")]
    Run(Run),
    #[serde(rename = "host.total")]
    Total(Total),
    #[serde(rename = "host.child")]
    Child(Child),
    #[serde(rename = "host.intervention")]
    Intervention(Intervention),
    #[serde(rename = "host.check")]
    Check(Check),
    #[serde(rename = "host.gap")]
    Gap(Gap),
    #[serde(rename = "host.version")]
    Version(Version),
    #[serde(rename = "host.coverage")]
    Coverage(Coverage),
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum State { Queued, Starting, Running, Review, Failed, Done }

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Verdict {
    #[default]
    Unreviewed,
    /// Accepted with no correction and no earlier rejection.
    Pass,
    PassAfterRework,
    Partial,
    Rejected,
    Withdrawn,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Interruption {
    #[default]
    None,
    User,
    Capacity,
    Error,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Evidence {
    #[default]
    None,
    Check,
    User,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Tag { Clarification, ScopeChange, Correction, Approval, Capacity, Environment, Other, Unknown }

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Teller { User, Board }

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role { Standalone, Delegated }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Lifecycle { pub(super) state: State, pub(super) elapsed_ms: u64 }

/// Frozen when the task is first seen. The ratings stay unknown until a classifier exists.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Shape {
    pub(super) family: Option<String>,
    pub(super) operation: Option<String>,
    pub(super) complexity: Option<u8>,
    pub(super) difficulty: Option<u8>,
    pub(super) ambiguity: Option<String>,
    pub(super) classifier_version: Option<String>,
    pub(super) role: Role,
    pub(super) parent_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Model {
    pub(super) run_id: String,
    pub(super) provider: Provider,
    pub(super) requested_model: String,
    pub(super) served_model: Option<String>,
    pub(super) requested_effort: Option<String>,
    pub(super) served_effort: Option<String>,
    pub(super) permission_class: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reading {
    pub(super) run_id: String,
    pub(super) prompt_id: String,
    pub(super) turn_id: String,
    pub(super) call_id: String,
    pub(super) input: Metric,
    pub(super) cache_read: Metric,
    pub(super) cache_write: Metric,
    pub(super) output: Metric,
    pub(super) reasoning: Metric,
    pub(super) reasoning_ms: Metric,
    pub(super) elapsed_ms: Metric,
    pub(super) tool_wait_ms: Metric,
}

impl Reading {
    pub(super) const fn metrics(&self) -> [(&'static str, &Metric); 8] {
        [
            ("input", &self.input),
            ("cache_read", &self.cache_read),
            ("cache_write", &self.cache_write),
            ("output", &self.output),
            ("reasoning", &self.reasoning),
            ("reasoning_ms", &self.reasoning_ms),
            ("elapsed_ms", &self.elapsed_ms),
            ("tool_wait_ms", &self.tool_wait_ms),
        ]
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Outcome {
    pub(super) verdict: Verdict,
    pub(super) check_pass_count: u64,
    pub(super) check_fail_count: u64,
    pub(super) correction_count: u64,
    pub(super) interruption_class: Interruption,
    pub(super) evidence_kind: Evidence,
}

/// The time of one turn. Waits that overlap count once in `waiting_ms`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Turn {
    pub(super) run_id: String,
    pub(super) turn_id: String,
    pub(super) end: End,
    pub(super) wall_ms: Metric,
    pub(super) first_output_ms: Metric,
    pub(super) tool_wait_ms: Metric,
    pub(super) user_wait_ms: Metric,
    pub(super) waiting_ms: Metric,
    /// Generation, queueing and transport together. It is not reasoning time.
    pub(super) unattributed_ms: Metric,
    pub(super) reasoning_ms: Metric,
}

impl Turn {
    pub(super) const fn metrics(&self) -> [(&'static str, &Metric); 7] {
        [
            ("turn_wall_ms", &self.wall_ms),
            ("turn_first_output_ms", &self.first_output_ms),
            ("turn_tool_wait_ms", &self.tool_wait_ms),
            ("turn_user_wait_ms", &self.user_wait_ms),
            ("turn_waiting_ms", &self.waiting_ms),
            ("turn_unattributed_ms", &self.unattributed_ms),
            ("turn_reasoning_ms", &self.reasoning_ms),
        ]
    }
}

/// One attempt on the board. Times are relative to the start of the measurement, to the second.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Run {
    pub(super) queued_ms: Metric,
    pub(super) start_ms: u64,
    pub(super) end_ms: Option<u64>,
}

/// The provider's own running total beside the sum of its readings, over the same interval.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Total { pub(super) reported: u64, pub(super) summed: u64 }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Child { pub(super) is_included: bool, pub(super) is_measured: bool }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Intervention { pub(super) tag: Tag, pub(super) told_by: Teller }

/// One run of a task's checks. The board has no version for a check and does not mark any as optional.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Check { pub(super) has_passed: bool }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Gap { pub(super) reason: Reason }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Version {
    pub(super) provider: Provider,
    pub(super) version: Option<[u32; 3]>,
    pub(super) is_reviewed: bool,
}

/// One per measurement. The starts come from the board and not from the parsers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Coverage {
    /// None without the permission to count them.
    pub(super) eligible_starts: Option<u64>,
    pub(super) observed_starts: u64,
    pub(super) repeated_readings: u64,
    pub(super) unrecognized_labels: u64,
    pub(super) dropped: BTreeMap<Dropped, u64>,
    pub(super) pauses: u64,
    /// False while it runs, and for good if it was cut off.
    pub(super) has_ended: bool,
}

/// One invented record of each kind, for the user to look at before agreeing.
pub(super) fn examples() -> Vec<(&'static str, Record)> {
    let id = |text: &str| text.to_owned();
    let bodies = [
        ("The state of a task and the time since it was first measured", Body::Lifecycle(Lifecycle { state: State::Running, elapsed_ms: 20_000 })),
        ("What kind of task it is. The ratings stay unknown for now", Body::Shape(Shape {
            family: None, operation: None, complexity: None, difficulty: None, ambiguity: None, classifier_version: None,
            role: Role::Standalone, parent_id: None,
        })),
        ("The settings of a run. Another model or effort begins another run", Body::Model(Model {
            run_id: id("run-1"), provider: Provider::Codex, requested_model: id("gpt-5"), served_model: Some(id("gpt-5")),
            requested_effort: Some(id("medium")), served_effort: None, permission_class: id("ask"),
        })),
        ("One reading of a provider's token counts", Body::Usage(Box::new(Reading {
            run_id: id("run-1"), prompt_id: id("prompt-1"), turn_id: id("turn-1"), call_id: id("call-1"),
            input: Metric::tokens(100), cache_read: Metric::tokens(70), cache_write: Metric::tokens(0),
            output: Metric::tokens(20), reasoning: Metric::tokens(5), reasoning_ms: Metric::no_ms(Reason::Unsupported),
            elapsed_ms: Metric::no_ms(Reason::Unsupported), tool_wait_ms: Metric::no_ms(Reason::Unsupported),
        }))),
        ("How a task turned out. Only you can accept or reject", Body::Outcome(Outcome {
            verdict: Verdict::Pass, check_pass_count: 1, evidence_kind: Evidence::User, ..Outcome::default()
        })),
        ("The time of one turn. Waits that overlap count once", Body::Turn(Box::new(Turn {
            run_id: id("run-1"), turn_id: id("turn-1"), end: End::Completed, wall_ms: Metric::ms(20_000),
            first_output_ms: Metric::ms(900), tool_wait_ms: Metric::derived_ms(7_000), user_wait_ms: Metric::derived_ms(6_000),
            waiting_ms: Metric::derived_ms(11_000), unattributed_ms: Metric::derived_ms(9_000),
            reasoning_ms: Metric::no_ms(Reason::Unsupported),
        }))),
        ("One attempt on the board, from the start of the measurement", Body::Run(Run {
            queued_ms: Metric::derived_ms(3_000), start_ms: 5_000, end_ms: Some(25_000),
        })),
        ("The provider's own total beside the sum of the readings", Body::Total(Total { reported: 190, summed: 190 })),
        ("A subagent, and whether its use is known", Body::Child(Child { is_included: false, is_measured: true })),
        ("Why you or the board had to step in", Body::Intervention(Intervention { tag: Tag::Correction, told_by: Teller::User })),
        ("One run of a task's checks", Body::Check(Check { has_passed: true })),
        ("A stretch that was not measured", Body::Gap(Gap { reason: Reason::Reset })),
        ("The provider version that wrote a source", Body::Version(Version { provider: Provider::Codex, version: Some([0, 150, 0]), is_reviewed: true })),
        ("How much was seen, and what was left out and why", Body::Coverage(Coverage {
            eligible_starts: Some(4), observed_starts: 3, repeated_readings: 1, dropped: BTreeMap::from([(Dropped::Quarantined, 2)]),
            ..Coverage::default()
        })),
    ];
    let record = |(index, (what, body)): (usize, (&'static str, Body))| {
        let scope = matches!(body, Body::Usage(_)).then_some(Scope::Call);
        let record = Record {
            task_id: id("task-1"), event_id: format!("event-{}", index + 1), revision: 1, root_id: id("task-1"),
            worker_id: id("worker-1"), source: id("example"), scope, calls: scope.map(|_| 1), body,
        };
        (what, record)
    };
    bodies.into_iter().enumerate().map(record).collect()
}

impl Record {
    /// For a line read back from disk, which somebody may have changed.
    pub(super) fn is_sound(&self) -> bool {
        let is_id = |id: &str| (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        let ids = [&self.task_id, &self.event_id, &self.root_id, &self.worker_id];
        let has_sound_metrics = match &self.body {
            Body::Usage(it) => it.metrics().iter().enumerate().all(|(index, (_, metric))| {
                metric.is_sound(if index < 5 { Unit::Tokens } else { Unit::Ms })
            }),
            Body::Turn(it) => it.metrics().iter().all(|(_, metric)| metric.is_sound(Unit::Ms)),
            _ => true,
        };
        self.revision > 0 && ids.into_iter().all(|id| is_id(id)) && has_sound_metrics
    }

    /// The shared contract's form of a record, or none if the contract has no place for it.
    /// A step or an interval is no call, so it is left out and not passed off as one.
    pub(super) fn frame(&self, seq: u64) -> Option<Value> {
        let is_shared = match &self.body {
            Body::Lifecycle(_) | Body::Model(_) | Body::Outcome(_) => true,
            Body::Usage(_) => self.scope == Some(Scope::Call),
            _ => false,
        };
        if !is_shared {
            return None;
        }
        let mut body = serde_json::to_value(&self.body).ok()?;
        let mut record = body["record"].take();
        record["task_id"] = json!(self.task_id);
        record["event_id"] = json!(self.event_id);
        record["revision"] = json!(self.revision);
        Some(json!({"method": "event", "params": {"stream": "s1", "seq": seq, "topic": body["topic"], "record": record}}))
    }
}
