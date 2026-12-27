//! Turns facts into records. It gives each native identity a random one, counts a repeat once,
//! numbers corrections, and refuses a call that another run already has. It reads nothing itself.

use super::fact::{Dropped, End, Fact, Usage, Wait};
use super::labels;
use super::metric::{Metric, Reason};
use super::record::{
    Body, Check, Child, Coverage, Evidence, Gap, Interruption, Intervention, Lifecycle, Model, Outcome, Reading,
    Record, Role, Run, Shape, State, Tag, Teller, Total, Turn, Verdict, Version,
};
use super::time::{covered, Span};
use super::Provider;
use std::collections::{HashMap, HashSet};

const UNATTRIBUTED: &str = "unattributed";

/// One board task, by the host's own number, and the goal that it serves.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct Place {
    pub(super) task: u32,
    pub(super) root: u32,
}

/// What the board asked for. The words are checked before they go anywhere.
#[derive(Clone, Debug, Default)]
pub(super) struct Asked {
    pub(super) model: String,
    pub(super) effort: String,
    pub(super) permission: String,
}

#[derive(Default)]
struct OpenTurn {
    key: Option<String>,
    start: Option<u64>,
    waits: Vec<(Wait, Span)>,
    reasoning: Vec<Span>,
}

/// One source under measurement: a session's file, or a subagent's.
pub(super) struct Stream {
    provider: Provider,
    place: Place,
    /// Native and unique in this process, such as the task, attempt and subagent.
    worker: String,
    asked: Asked,
    allows_unreviewed: bool,
    is_set_aside: bool,
    segment: u32,
    configured: Option<(Option<String>, Option<String>)>,
    /// The model of the run's readings, once it has one. A reading can leave it unknown.
    served: Option<Option<String>>,
    has_run: bool,
    turn: OpenTurn,
}

impl Stream {
    pub(super) fn new(provider: Provider, place: Place, worker: String, asked: Asked, allows_unreviewed: bool) -> Self {
        Self {
            provider,
            place,
            worker,
            asked,
            allows_unreviewed,
            // Nothing counts before the source says which version wrote it.
            is_set_aside: !allows_unreviewed,
            segment: 0,
            configured: None,
            served: None,
            has_run: false,
            turn: OpenTurn::default(),
        }
    }

    /// Another attempt is another run, and the board can have changed its settings.
    pub(super) fn restart(&mut self, asked: Asked) {
        if self.has_run {
            (self.segment, self.served, self.has_run) = (self.segment + 1, None, false);
        }
        (self.asked, self.configured) = (asked, None);
        self.rebase();
    }

    /// After a pause, nothing connects what comes to what was open.
    pub(super) fn rebase(&mut self) {
        self.turn = OpenTurn::default();
    }
}

struct Entry {
    event_id: String,
    revision: u64,
    body: Body,
    owner: String,
}

pub(super) struct Ledger {
    identities: HashMap<String, String>,
    entries: HashMap<String, Entry>,
    outcomes: HashMap<Place, (Outcome, bool)>,
    listed: HashSet<String>,
    coverage: Coverage,
    gaps: u64,
    calls: u64,
    readings: u64,
    /// Records that nobody has taken yet.
    fresh: Vec<Record>,
    make_identity: fn() -> anyhow::Result<String>,
}

impl Ledger {
    pub(super) fn new(listed: HashSet<String>, counts_starts: bool, make_identity: fn() -> anyhow::Result<String>) -> Self {
        Self {
            identities: HashMap::new(),
            entries: HashMap::new(),
            outcomes: HashMap::new(),
            listed,
            coverage: Coverage { eligible_starts: counts_starts.then_some(0), ..Coverage::default() },
            gaps: 0,
            calls: 0,
            readings: 0,
            fresh: Vec::new(),
            make_identity,
        }
    }

    pub(super) fn take_records(&mut self) -> Vec<Record> {
        std::mem::take(&mut self.fresh)
    }

    pub(super) const fn readings(&self) -> u64 {
        self.readings
    }

    pub(super) const fn calls(&self) -> u64 {
        self.calls
    }

    pub(super) const fn gaps(&self) -> u64 {
        self.gaps
    }

    pub(super) fn set_aside(&self) -> u64 {
        self.coverage.dropped.values().sum()
    }

    fn identity(&mut self, native: &str) -> anyhow::Result<String> {
        if let Some(id) = self.identities.get(native) {
            return Ok(id.clone());
        }
        let id = (self.make_identity)()?;
        self.identities.insert(native.to_owned(), id.clone());
        Ok(id)
    }

    /// A repeat adds nothing, and a change is the next revision.
    fn put(&mut self, key: String, place: Place, worker: &str, source: String, body: Body) -> anyhow::Result<()> {
        self.put_reading(key, place, worker, source, body, None)
    }

    fn put_reading(
        &mut self, key: String, place: Place, worker: &str, source: String, body: Body, usage: Option<&Usage>,
    ) -> anyhow::Result<()> {
        let (event_id, revision) = match self.entries.get(&key) {
            Some(entry) if entry.body == body => {
                self.coverage.repeated_readings += u64::from(usage.is_some());
                return Ok(());
            }
            Some(entry) => (entry.event_id.clone(), entry.revision + 1),
            None => ((self.make_identity)()?, 1),
        };
        if revision == 1 {
            match &body {
                Body::Usage(_) => {
                    self.readings += 1;
                    self.calls += usage.and_then(|usage| usage.calls).unwrap_or(0);
                }
                Body::Gap(_) => self.gaps += 1,
                _ => {}
            }
        }
        let record = Record {
            task_id: self.identity(&format!("task {}", place.task))?,
            event_id: event_id.clone(),
            revision,
            root_id: self.identity(&format!("task {}", place.root))?,
            worker_id: self.identity(&format!("worker {worker}"))?,
            source,
            scope: usage.map(|usage| usage.scope),
            calls: usage.and_then(|usage| usage.calls),
            body: body.clone(),
        };
        self.fresh.push(record);
        self.entries.insert(key, Entry { event_id, revision, body, owner: worker.to_owned() });
        Ok(())
    }

    // ---- From a provider

    pub(super) fn take(&mut self, stream: &mut Stream, fact: Fact) -> anyhow::Result<()> {
        match fact {
            Fact::Version(raw) => self.version(stream, &raw),
            Fact::Config { model, effort } => {
                self.configure(stream, model, effort);
                Ok(())
            }
            Fact::TurnStart { key, at } => self.start_turn(stream, key, at),
            Fact::TurnEnd { key, end, at, wall_ms, first_output_ms } => {
                if key.is_some() && stream.turn.key.is_some() && key != stream.turn.key {
                    return Ok(());
                }
                stream.turn.key = stream.turn.key.take().or(key);
                self.end_turn(stream, end, at, wall_ms, first_output_ms)
            }
            Fact::Reasoning(span) => {
                stream.turn.reasoning.push(span);
                Ok(())
            }
            Fact::Wait(kind, span) => {
                stream.turn.waits.push((kind, span));
                Ok(())
            }
            Fact::Usage(usage) => self.usage(stream, usage),
            Fact::Child { key, is_included } => self.child(stream, &key, is_included, false),
            Fact::Reconcile { reported, summed } => {
                if stream.is_set_aside {
                    return Ok(());
                }
                let body = Body::Total(Total { reported, summed });
                self.put(format!("total {}", stream.worker), stream.place, &stream.worker, source(stream), body)
            }
            Fact::Dropped(why) => {
                self.drop(why);
                Ok(())
            }
            Fact::Gap(reason) => self.gap(stream.place, &stream.worker, source(stream), reason),
        }
    }

    pub(super) fn drop(&mut self, why: Dropped) {
        *self.coverage.dropped.entry(why).or_default() += 1;
    }

    pub(super) fn gap(&mut self, place: Place, worker: &str, source: String, reason: Reason) -> anyhow::Result<()> {
        let key = format!("gap {worker} {}", self.gaps);
        self.put(key, place, worker, source, Body::Gap(Gap { reason }))
    }

    pub(super) fn stream_gap(&mut self, stream: &Stream, reason: Reason) -> anyhow::Result<()> {
        self.gap(stream.place, &stream.worker, source(stream), reason)
    }

    fn version(&mut self, stream: &mut Stream, raw: &str) -> anyhow::Result<()> {
        let version = labels::version(raw);
        let is_reviewed = version.is_some_and(|version| labels::is_reviewed(stream.provider, version));
        stream.is_set_aside = !is_reviewed && !stream.allows_unreviewed;
        let body = Body::Version(Version {
            provider: stream.provider,
            version: version.map(|(major, minor, patch)| [major, minor, patch]),
            is_reviewed,
        });
        let key = format!("version {} {version:?}", stream.worker);
        self.put(key, stream.place, &stream.worker, source(stream), body)
    }

    /// Another model or effort is another run, even in the same session.
    fn configure(&mut self, stream: &mut Stream, model: Option<String>, effort: Option<String>) {
        let next = Some((model, effort));
        if stream.configured != next {
            if stream.configured.is_some() && stream.has_run {
                (stream.segment, stream.served, stream.has_run) = (stream.segment + 1, None, false);
            }
            stream.configured = next;
        }
    }

    /// The run of a reading, or of a turn when there is none. A reading by another model, or by one
    /// that is not known, never joins the run of a known one.
    fn run(&mut self, stream: &mut Stream, reading: Option<&Usage>) -> anyhow::Result<(String, String)> {
        let is_side = reading.is_some_and(|usage| usage.is_side);
        let served = reading.and_then(|usage| usage.model.as_deref()).and_then(|raw| self.known_model(raw));
        if reading.is_some() && !is_side {
            stream.segment += u32::from(stream.served.as_ref().is_some_and(|earlier| *earlier != served));
            stream.served = Some(served.clone());
        }
        // A side call has a model of its own, and says nothing of the conversation's.
        let worker = if is_side { format!("{} side", stream.worker) } else { stream.worker.clone() };
        let native = if is_side {
            format!("{worker} {}", served.as_deref().unwrap_or("unknown"))
        } else {
            stream.has_run = true;
            format!("{worker} {}", stream.segment)
        };
        let (model, effort) = match (&stream.configured, is_side) {
            (Some((model, effort)), false) => (model.clone(), effort.clone()),
            _ => (None, None),
        };
        let asked = |config: Option<String>, board: &str| config.unwrap_or_else(|| if is_side { String::new() } else { board.to_owned() });
        let (model, effort) = (asked(model, &stream.asked.model), asked(effort, &stream.asked.effort));
        let run_id = self.identity(&format!("run {native}"))?;
        let body = Body::Model(Model {
            run_id: run_id.clone(),
            provider: stream.provider,
            requested_model: self.known_model(&model).unwrap_or_else(|| "unknown".to_owned()),
            served_model: if is_side { served } else { stream.served.clone().flatten() },
            requested_effort: labels::effort(&effort),
            // No provider says which effort was really used.
            served_effort: None,
            permission_class: labels::permission(&stream.asked.permission).to_owned(),
        });
        self.put(format!("run {native}"), stream.place, &worker, source(stream), body)?;
        Ok((run_id, worker))
    }

    fn known_model(&mut self, raw: &str) -> Option<String> {
        let name = labels::model(raw, &self.listed);
        self.coverage.unrecognized_labels += u64::from(name.is_none() && !raw.is_empty());
        name
    }

    fn usage(&mut self, stream: &mut Stream, usage: Usage) -> anyhow::Result<()> {
        if stream.is_set_aside {
            self.drop(Dropped::Quarantined);
            return Ok(());
        }
        // A call's identity is the provider's, so a copy in another session is found. A step or an
        // interval only means something within its own source.
        let key = match usage.scope {
            super::fact::Scope::Call if !usage.key.starts_with("total-") => format!("call {} {}", stream.provider.name(), usage.key),
            _ => format!("reading {} {}", stream.worker, usage.key),
        };
        let side = format!("{} side", stream.worker);
        let owner = if usage.is_side { &side } else { &stream.worker };
        if self.entries.get(&key).is_some_and(|entry| entry.owner != *owner) {
            self.drop(Dropped::SharedCall);
            return Ok(());
        }
        // A corrected line of a call that is already counted stays in the run that it had.
        let kept = self.entries.get(&key).and_then(|entry| match &entry.body {
            Body::Usage(reading) => Some((reading.run_id.clone(), reading.turn_id.clone(), reading.prompt_id.clone())),
            _ => None,
        });
        let (run_id, worker) = match &kept {
            Some((run_id, _, _)) => (run_id.clone(), owner.clone()),
            None => self.run(stream, Some(&usage))?,
        };
        let (turn_id, prompt_id) = match (&kept, &usage.turn) {
            (Some((_, turn_id, prompt_id)), _) => (turn_id.clone(), prompt_id.clone()),
            (None, Some(turn)) => (
                self.identity(&format!("turn {} {turn}", stream.worker))?,
                self.identity(&format!("prompt {} {turn}", stream.worker))?,
            ),
            (None, None) => (UNATTRIBUTED.to_owned(), UNATTRIBUTED.to_owned()),
        };
        let body = Body::Usage(Box::new(Reading {
            run_id,
            prompt_id,
            turn_id,
            call_id: self.identity(&key)?,
            input: usage.counts.input,
            cache_read: usage.counts.cache_read,
            cache_write: usage.counts.cache_write,
            output: usage.counts.output,
            reasoning: usage.counts.reasoning,
            // Times are known per turn, never per reading.
            reasoning_ms: Metric::no_ms(Reason::Unsupported),
            elapsed_ms: Metric::no_ms(Reason::Unsupported),
            tool_wait_ms: Metric::no_ms(Reason::Unsupported),
        }));
        self.put_reading(key, stream.place, &worker, source(stream), body, Some(&usage))
    }

    fn start_turn(&mut self, stream: &mut Stream, key: String, at: Option<u64>) -> anyhow::Result<()> {
        if stream.turn.key.as_ref() == Some(&key) {
            return Ok(());
        }
        if stream.turn.key.is_some() {
            self.end_turn(stream, End::Unstated, None, None, None)?;
        }
        stream.turn = OpenTurn { key: Some(key), start: at, ..OpenTurn::default() };
        Ok(())
    }

    fn end_turn(
        &mut self, stream: &mut Stream, end: End, at: Option<u64>, wall_ms: Option<u64>, first_output_ms: Option<u64>,
    ) -> anyhow::Result<()> {
        let turn = std::mem::take(&mut stream.turn);
        if end == End::Aborted {
            self.interrupted(stream.place, Interruption::User)?;
        }
        let Some(key) = turn.key.filter(|_| !stream.is_set_aside) else { return Ok(()) };
        let (run_id, worker) = self.run(stream, None)?;
        let whole = turn.start.zip(at).and_then(|(start, end)| Span::new(start, end));
        let absent = Metric::no_ms(if turn.start.is_none() { Reason::BaselineMissing } else { Reason::AbsentMarker });
        let part = |is_recorded: bool, kinds: &[Wait]| match whole {
            _ if !is_recorded => Metric::no_ms(Reason::Unsupported),
            Some(whole) => {
                let waits: Vec<Span> = turn.waits.iter().filter(|(kind, _)| kinds.contains(kind)).map(|(_, span)| *span).collect();
                Metric::derived_ms(covered(&waits, whole))
            }
            None => absent,
        };
        let has = stream.provider.marks();
        let waiting_ms = part(has.tools, &[Wait::Tool, Wait::User]);
        let body = Body::Turn(Box::new(Turn {
            run_id,
            turn_id: self.identity(&format!("turn {} {key}", stream.worker))?,
            end,
            wall_ms: match (wall_ms, whole) {
                (Some(reported), _) => Metric::ms(reported),
                (None, Some(whole)) => Metric::derived_ms(whole.length()),
                (None, None) => absent,
            },
            first_output_ms: first_output_ms.map_or(
                Metric::no_ms(if has.first_output { Reason::AbsentMarker } else { Reason::Unsupported }),
                Metric::ms,
            ),
            tool_wait_ms: part(has.tools, &[Wait::Tool]),
            user_wait_ms: part(has.approvals, &[Wait::User]),
            unattributed_ms: match (whole, waiting_ms.value) {
                (Some(whole), Some(waiting)) => Metric::derived_ms(whole.length() - waiting),
                _ => Metric { reason: waiting_ms.reason, ..Metric::no_ms(Reason::AbsentMarker) },
            },
            waiting_ms,
            reasoning_ms: match whole {
                _ if !has.reasoning => Metric::no_ms(Reason::Unsupported),
                Some(whole) => Metric::derived_ms(covered(&turn.reasoning, whole)),
                None => absent,
            },
        }));
        self.put(format!("turn {} {key}", stream.worker), stream.place, &worker, source(stream), body)
    }

    /// `is_measured` says that the child's own source is under measurement too.
    pub(super) fn child(&mut self, stream: &Stream, key: &str, is_included: bool, is_measured: bool) -> anyhow::Result<()> {
        let key = format!("child {} {key}", stream.place.task);
        if !is_measured && self.entries.contains_key(&key) {
            return Ok(());
        }
        let body = Body::Child(Child { is_included, is_measured });
        self.put(key, stream.place, &stream.worker, source(stream), body)
    }

    // ---- From the board

    fn put_board(&mut self, key: String, place: Place, body: Body) -> anyhow::Result<()> {
        self.put(key, place, &format!("{}", place.task), "board".to_owned(), body)
    }

    pub(super) fn seen(&mut self, place: Place, parent: Option<u32>) -> anyhow::Result<()> {
        let key = format!("shape {}", place.task);
        if self.entries.contains_key(&key) {
            return Ok(());
        }
        let parent_id = parent.map(|parent| self.identity(&format!("task {parent}"))).transpose()?;
        self.put_board(key, place, Body::Shape(Shape {
            family: None,
            operation: None,
            complexity: None,
            difficulty: None,
            ambiguity: None,
            classifier_version: None,
            role: if parent_id.is_some() { Role::Delegated } else { Role::Standalone },
            parent_id,
        }))?;
        self.outcome(place)
    }

    pub(super) fn state(&mut self, place: Place, state: State, elapsed_ms: u64) -> anyhow::Result<()> {
        self.put_board(format!("state {}", place.task), place, Body::Lifecycle(Lifecycle { state, elapsed_ms }))
    }

    pub(super) fn attempt(&mut self, place: Place, attempt: u32, run: Run) -> anyhow::Result<()> {
        self.put_board(format!("attempt {} {attempt}", place.task), place, Body::Run(run))
    }

    pub(super) fn started(&mut self) {
        if let Some(starts) = &mut self.coverage.eligible_starts {
            *starts += 1;
        }
    }

    /// The first reading of a start that the board counted too.
    pub(super) fn observed(&mut self) {
        self.coverage.observed_starts += 1;
    }

    pub(super) fn checked(&mut self, place: Place, event: i64, has_passed: bool) -> anyhow::Result<()> {
        self.put_board(format!("check {event}"), place, Body::Check(Check { has_passed }))?;
        let (outcome, _) = self.outcomes.entry(place).or_default();
        if has_passed { outcome.check_pass_count += 1 } else { outcome.check_fail_count += 1 }
        if outcome.evidence_kind == Evidence::None {
            outcome.evidence_kind = Evidence::Check;
        }
        self.outcome(place)
    }

    pub(super) fn intervened(&mut self, place: Place, event: i64, tag: Tag, told_by: Teller) -> anyhow::Result<()> {
        self.put_board(format!("intervention {event}"), place, Body::Intervention(Intervention { tag, told_by }))?;
        if tag == Tag::Correction {
            self.outcomes.entry(place).or_default().0.correction_count += 1;
            return self.outcome(place);
        }
        Ok(())
    }

    pub(super) fn interrupted(&mut self, place: Place, class: Interruption) -> anyhow::Result<()> {
        self.outcomes.entry(place).or_default().0.interruption_class = class;
        self.outcome(place)
    }

    /// Only the user's own word. A passing check is not one.
    pub(super) fn judged(&mut self, place: Place, verdict: Verdict) -> anyhow::Result<()> {
        let (outcome, was_rejected) = self.outcomes.entry(place).or_default();
        *was_rejected |= matches!(verdict, Verdict::Rejected | Verdict::Partial);
        let has_rework = *was_rejected || outcome.correction_count > 0;
        outcome.verdict = if verdict == Verdict::Pass && has_rework { Verdict::PassAfterRework } else { verdict };
        outcome.evidence_kind = Evidence::User;
        self.outcome(place)
    }

    fn outcome(&mut self, place: Place) -> anyhow::Result<()> {
        let outcome = self.outcomes.entry(place).or_default().0.clone();
        self.put_board(format!("outcome {}", place.task), place, Body::Outcome(outcome))
    }

    pub(super) fn paused(&mut self) {
        self.coverage.pauses += 1;
    }

    pub(super) fn ended(&mut self) {
        self.coverage.has_ended = true;
    }

    /// Say how much was seen, if that has changed.
    pub(super) fn cover(&mut self) -> anyhow::Result<()> {
        let body = Body::Coverage(self.coverage.clone());
        self.put("coverage".to_owned(), Place { task: 0, root: 0 }, "host", "board".to_owned(), body)
    }
}

fn source(stream: &Stream) -> String {
    let mark = if stream.allows_unreviewed { "+unreviewed" } else { "" };
    format!("{}-{}{mark}", stream.provider.name(), super::ADAPTER_VERSION)
}
