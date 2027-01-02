//! Pure turn-reconciled Codex JSONL session usage meter matching `hub_io.py:session_usage_report`.

use core::fmt;
use core::marker::PhantomData;
use std::collections::{BTreeMap, BTreeSet};

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

use crate::longhorizen_core::error::CoreError;

/// Options controlling [`parse_codex_session_lines`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeterOpts {
    /// Expected session metadata ID, when metering a specific thread.
    pub expected_thread: Option<String>,
    /// Start metering at the most recent goal recorded with `tokensUsed == 0`.
    pub since_goal: bool,
    /// Optional inclusive starting turn number (1-indexed).
    pub from_turn: Option<u64>,
    /// Optional inclusive ending turn number (must close in the recording).
    pub through_turn: Option<u64>,
    /// Include per-turn breakdowns and compaction resumption records.
    pub details: bool,
}

/// Per-setting response count in [`SessionUsageSummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSettingCount {
    /// Sanitized model label (or `"unknown"`).
    pub model: String,
    /// Sanitized effort label (or `"unknown"`).
    pub effort: String,
    /// Count of measured responses under this setting.
    pub responses: u64,
}

/// Per-turn usage row included when [`SessionMeterOpts::details`] is `true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTurnRow {
    /// 1-indexed turn number.
    pub turn: u64,
    /// Turn close state (`"closed"`, `"aborted"`, `"interrupted"`, or `"open"`).
    pub state: String,
    /// Measured response count.
    pub responses: u64,
    /// Uncached input tokens.
    pub fresh: u64,
    /// Cached input tokens.
    pub cached: u64,
    /// Output tokens.
    pub output: u64,
    /// `fresh + output`.
    pub fresh_plus_output: u64,
    /// `fresh + cached + output`.
    pub total: u64,
    /// Responses immediately following a compaction event.
    pub resumed_responses: u64,
    /// Fresh tokens consumed on resumed responses.
    pub resumed_fresh: u64,
}

/// Compaction resumption entry included when [`SessionMeterOpts::details`] is `true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionResumptionRow {
    /// 1-indexed turn number where the resumed response occurred.
    pub turn: u64,
    /// Input tokens (`fresh + cached`) of the immediately preceding response in range, if any.
    pub before_input: Option<u64>,
    /// Fresh tokens on the resumed response.
    pub fresh: u64,
    /// Cached tokens on the resumed response.
    pub cached: u64,
}

/// Reconciled Codex session token usage summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionUsageSummary {
    /// Session metadata ID.
    pub thread_id: String,
    /// Inclusive starting turn number.
    pub from_turn: u64,
    /// Inclusive ending turn number.
    pub through_turn: u64,
    /// Whether range selection used the latest goal.
    pub since_goal: bool,
    /// Final turn state (`"closed"`, `"aborted"`, or `"open"`).
    pub last_turn: String,
    /// Count of aborted turns inside the selected range.
    pub aborted: u64,
    /// Count of duplicate cumulative counter events inside the selected range.
    pub duplicates: u64,
    /// Count of compaction events inside the selected range.
    pub compactions: u64,
    /// Count of responses immediately following compaction.
    pub resumed_responses: u64,
    /// Fresh tokens on resumed responses.
    pub resumed_fresh: u64,
    /// Total measured responses in range.
    pub responses: u64,
    /// Total uncached input tokens.
    pub fresh: u64,
    /// Total cached input tokens.
    pub cached: u64,
    /// Total output tokens.
    pub output: u64,
    /// `fresh + output`.
    pub fresh_plus_output: u64,
    /// `fresh + cached + output`.
    pub total: u64,
    /// Peak single-response input (`fresh + cached`).
    pub peak_input: u64,
    /// Sorted per-`(model, effort)` response counts.
    pub settings: Vec<SessionSettingCount>,
    /// Interrupted turns strictly prior to `from_turn`, if any.
    pub prior_interrupted_turns: Option<Vec<u64>>,
    /// Per-turn breakdown (only when `opts.details == true`).
    pub turns: Option<Vec<SessionTurnRow>>,
    /// Compaction resumption details (only when `opts.details == true`).
    pub resumptions: Option<Vec<SessionResumptionRow>>,
}

#[derive(Deserialize)]
struct RawLine {
    #[serde(rename = "type")] kind: String,
    #[serde(default, deserialize_with = "de_opt_obj")] payload: Option<RawPayload>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawPayload {
    #[serde(deserialize_with = "de_opt_str")] id: Option<String>,
    #[serde(deserialize_with = "de_opt_str")] turn_id: Option<String>,
    #[serde(deserialize_with = "de_opt_str")] model: Option<String>,
    #[serde(deserialize_with = "de_opt_str")] effort: Option<String>,
    #[serde(rename = "type", deserialize_with = "de_opt_str")] kind: Option<String>,
    #[serde(deserialize_with = "de_opt_obj")] goal: Option<RawGoal>,
    #[serde(deserialize_with = "de_opt_obj")] info: Option<RawTokenInfo>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawGoal {
    #[serde(rename = "createdAt", deserialize_with = "de_opt_i64")] created_at: Option<i64>,
    #[serde(rename = "tokensUsed", deserialize_with = "de_opt_u64")] tokens_used: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawTokenInfo {
    #[serde(deserialize_with = "de_opt_obj")] total_token_usage: Option<RawCounters>,
    #[serde(deserialize_with = "de_opt_obj")] last_token_usage: Option<RawCounters>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawCounters {
    #[serde(deserialize_with = "de_opt_u64")] input_tokens: Option<u64>,
    #[serde(deserialize_with = "de_opt_u64")] cached_input_tokens: Option<u64>,
    #[serde(deserialize_with = "de_opt_u64")] output_tokens: Option<u64>,
    #[serde(deserialize_with = "de_opt_u64")] total_tokens: Option<u64>,
}

macro_rules! lenient_de {
    ($fn_name:ident $(<$t:ident>)? => $ret:ty; $($body:tt)*) => {
        fn $fn_name<'de, D: Deserializer<'de> $(, $t: Deserialize<'de>)?>(d: D) -> Result<Option<$ret>, D::Error> {
            struct V $(<$t>(PhantomData<$t>))?;
            impl<'de $(, $t: Deserialize<'de>)?> Visitor<'de> for V $(<$t>)? {
                type Value = Option<$ret>;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("any") }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                    while seq.next_element::<IgnoredAny>()?.is_some() {}
                    Ok(None)
                }
                fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(None) }
                fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(None) }
                fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
                $($body)*
            }
            d.deserialize_any(V $((PhantomData::<$t>))?)
        }
    };
}

lenient_de!(de_opt_obj<T> => T;
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        T::deserialize(de::value::MapAccessDeserializer::new(map)).map(Some)
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(None) }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(None) }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(None) }
);
lenient_de!(de_opt_str => String;
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> { Ok(Some(v.to_owned())) }
    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> { Ok(Some(v)) }
    fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Self::Value, A::Error> { while m.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {} Ok(None) }
    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(None) }
    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(None) }
);
lenient_de!(de_opt_u64 => u64;
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(Some(v)) }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(u64::try_from(v).ok()) }
    fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Self::Value, A::Error> { while m.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {} Ok(None) }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(None) }
);
lenient_de!(de_opt_i64 => i64;
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(Some(v)) }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> { Ok(i64::try_from(v).ok()) }
    fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Self::Value, A::Error> { while m.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {} Ok(None) }
    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(None) }
);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Counters { input: u64, cached: u64, output: u64, total: u64 }

impl Counters {
    fn checked_sub(self, prev: Self, lineno: usize) -> Result<Self, CoreError> {
        let gap = || CoreError::InvalidState(format!("Counter gap, reset or missing turn at line {lineno}. Usage unknown"));
        Ok(Self {
            input: self.input.checked_sub(prev.input).ok_or_else(gap)?,
            cached: self.cached.checked_sub(prev.cached).ok_or_else(gap)?,
            output: self.output.checked_sub(prev.output).ok_or_else(gap)?,
            total: self.total.checked_sub(prev.total).ok_or_else(gap)?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnState { Closed, Aborted, Interrupted }

impl TurnState {
    const fn as_str(self) -> &'static str {
        match self { Self::Closed => "closed", Self::Aborted => "aborted", Self::Interrupted => "interrupted" }
    }
}

struct Reading { turn: u64, model: String, effort: String, fresh: u64, cached: u64, output: u64, resumed: bool }

#[derive(Default)]
struct TurnAgg {
    responses: u64, fresh: u64, cached: u64, output: u64,
    fresh_plus_output: u64, total: u64, resumed_responses: u64, resumed_fresh: u64,
}

impl TurnAgg {
    fn add(&mut self, r: &Reading) -> Result<u64, CoreError> {
        let fpo = r.fresh.checked_add(r.output).ok_or(CoreError::Overflow("session_meter::fresh_plus_output"))?;
        let tot = fpo.checked_add(r.cached).ok_or(CoreError::Overflow("session_meter::total"))?;
        let inp = r.fresh.checked_add(r.cached).ok_or(CoreError::Overflow("session_meter::input"))?;
        self.responses = self.responses.saturating_add(1);
        self.fresh = self.fresh.checked_add(r.fresh).ok_or(CoreError::Overflow("session_meter::fresh"))?;
        self.cached = self.cached.checked_add(r.cached).ok_or(CoreError::Overflow("session_meter::cached"))?;
        self.output = self.output.checked_add(r.output).ok_or(CoreError::Overflow("session_meter::output"))?;
        self.fresh_plus_output = self.fresh_plus_output.checked_add(fpo).ok_or(CoreError::Overflow("session_meter::fpo"))?;
        self.total = self.total.checked_add(tot).ok_or(CoreError::Overflow("session_meter::total"))?;
        if r.resumed {
            self.resumed_responses = self.resumed_responses.saturating_add(1);
            self.resumed_fresh = self.resumed_fresh.checked_add(r.fresh).ok_or(CoreError::Overflow("session_meter::resumed_fresh"))?;
        }
        Ok(inp)
    }

    fn into_row(self, turn: u64, state: &str) -> SessionTurnRow {
        SessionTurnRow {
            turn, state: state.to_owned(), responses: self.responses, fresh: self.fresh,
            cached: self.cached, output: self.output, fresh_plus_output: self.fresh_plus_output,
            total: self.total, resumed_responses: self.resumed_responses, resumed_fresh: self.resumed_fresh,
        }
    }
}

/// Parses and reconciles Codex JSONL rollout lines matching `hub_io.py:session_usage_report`.
pub fn parse_codex_session_lines(lines: &[&str], opts: &SessionMeterOpts) -> Result<SessionUsageSummary, CoreError> {
    let (mut previous, mut rows, mut closes, mut goals) = (Counters::default(), Vec::new(), BTreeMap::new(), BTreeMap::new());
    let (mut repeats, mut compactions, mut started) = (Vec::new(), Vec::new(), BTreeSet::new());
    let (mut identity, mut active) = (None::<String>, None::<String>);
    let (mut model, mut effort) = ("unknown".to_string(), "unknown".to_string());
    let (mut turn, mut malformed, mut unmetered, mut after_compaction) = (0u64, 0u64, 0u64, false);

    for (idx, line) in lines.iter().enumerate() {
        let lineno = idx.saturating_add(1);
        let Ok(ev) = serde_json::from_str::<RawLine>(line) else { malformed = malformed.saturating_add(1); continue; };
        if ev.kind == "compacted" {
            compactions.push((turn, rows.len()));
            after_compaction = true;
            continue;
        }
        if !matches!(ev.kind.as_str(), "session_meta" | "turn_context" | "event_msg") { continue; }
        let Some(data) = ev.payload else { malformed = malformed.saturating_add(1); continue; };

        match ev.kind.as_str() {
            "session_meta" => {
                let id = data.id.filter(|s| !s.is_empty()).ok_or_else(|| CoreError::InvalidState("Mixed or mismatched Codex session metadata".into()))?;
                if identity.is_some() || opts.expected_thread.as_deref().is_some_and(|exp| id != exp) {
                    return Err(CoreError::InvalidState("Mixed or mismatched Codex session metadata".into()));
                }
                identity = Some(id);
            }
            "turn_context" => {
                if active.is_some() && data.turn_id.as_deref() == active.as_deref() {
                    model = sanitize_label(data.model.as_deref()).to_owned();
                    effort = sanitize_label(data.effort.as_deref()).to_owned();
                }
            }
            _ => match data.kind.as_deref().unwrap_or("") {
                "task_started" => {
                    let new_id = data.turn_id.filter(|s| !s.is_empty()).ok_or_else(|| {
                        CoreError::InvalidState(format!("Missing session header or overlapping turns at line {lineno}"))
                    })?;
                    if identity.is_none() || started.contains(&new_id) {
                        return Err(CoreError::InvalidState(format!("Missing session header or overlapping turns at line {lineno}")));
                    }
                    if active.is_some() { closes.insert(turn, TurnState::Interrupted); }
                    started.insert(new_id.clone());
                    active = Some(new_id);
                    turn = turn.saturating_add(1);
                    (model, effort) = ("unknown".to_string(), "unknown".to_string());
                }
                msg @ ("task_complete" | "turn_aborted") => {
                    if active.is_none() || data.turn_id.as_deref() != active.as_deref() {
                        return Err(CoreError::InvalidState(format!("Unmatched turn boundary at line {lineno}")));
                    }
                    closes.insert(turn, if msg == "task_complete" { TurnState::Closed } else { TurnState::Aborted });
                    active = None;
                    if opts.through_turn == Some(turn) { break; }
                }
                "thread_goal_updated" => {
                    if let Some((created_at, used)) = data.goal.and_then(|g| g.created_at.map(|at| (at, g.tokens_used))) {
                        let start_turn = if active.is_some() { turn } else { turn.saturating_add(1) };
                        goals.entry(created_at).or_insert((rows.len(), used, start_turn, repeats.len(), compactions.len()));
                    }
                }
                "token_count" => {
                    let Some(info) = data.info else { unmetered = unmetered.saturating_add(1); continue; };
                    let total = parse_counters(info.total_token_usage)?;
                    if total == previous { repeats.push(turn); continue; }
                    let delta = total.checked_sub(previous, lineno)?;
                    let last = parse_counters(info.last_token_usage)?;
                    if active.is_none() || delta != last {
                        return Err(CoreError::InvalidState(format!("Counter gap, reset or missing turn at line {lineno}. Usage unknown")));
                    }
                    let fresh = delta.input.checked_sub(delta.cached)
                        .ok_or_else(|| CoreError::InvalidTokenUsage("cached_input_tokens exceed input_tokens".into()))?;
                    rows.push(Reading { turn, model: model.clone(), effort: effort.clone(), fresh, cached: delta.cached, output: delta.output, resumed: after_compaction });
                    previous = total;
                    after_compaction = false;
                }
                _ => {}
            },
        }
    }

    if malformed > 0 || unmetered > 0 {
        return Err(CoreError::InvalidState(format!("Usage unknown. Malformed lines {malformed}, readings without counters {unmetered}")));
    }
    if opts.through_turn.is_some_and(|target| !closes.contains_key(&target)) {
        return Err(CoreError::InvalidState("Requested turn has not closed in this recording".into()));
    }
    let Some(thread_id) = identity.filter(|_| !rows.is_empty()) else {
        return Err(CoreError::InvalidState("No reconciled Codex token readings. Usage unknown".into()));
    };

    let (offset, first, dup_count, comp_count) = if opts.since_goal {
        let Some(&(off, used, start_turn, pr, pc)) = goals.values().next_back().filter(|_| opts.from_turn.is_none()) else {
            return Err(CoreError::InvalidState("Use --since-goal only for a recorded goal with no --from-turn".into()));
        };
        if used != Some(0) {
            return Err(CoreError::InvalidState("Initial goal counter unavailable. Select an explicit turn range".into()));
        }
        (off, start_turn, repeats.len().saturating_sub(pr), compactions.len().saturating_sub(pc))
    } else {
        let f = opts.from_turn.unwrap_or(1);
        let off = rows.iter().position(|r| r.turn >= f).unwrap_or(rows.len());
        (off, f, repeats.iter().filter(|&&t| t >= f).count(), compactions.iter().filter(|&&(_, i)| i >= off).count())
    };

    let interrupted: Vec<u64> = closes.iter().filter_map(|(&t, &st)| (st == TurnState::Interrupted).then_some(t)).collect();
    if let Some(last_int) = interrupted.last().copied().filter(|&n| first <= n) {
        return Err(CoreError::InvalidState(format!(
            "Missing closing event for turn {last_int}. Usage unknown. Select --from-turn {} or later for a separate reading",
            last_int.saturating_add(1)
        )));
    }
    if offset >= rows.len() {
        return Err(CoreError::InvalidState("No measured responses in the selected range".into()));
    }

    let mut per_turn: BTreeMap<u64, TurnAgg> = (first..=turn).map(|t| (t, TurnAgg::default())).collect();
    let (mut settings_map, mut totals, mut peak_input, mut resumptions) = (BTreeMap::new(), TurnAgg::default(), 0u64, Vec::new());

    for (i, r) in rows.iter().enumerate().skip(offset) {
        peak_input = peak_input.max(totals.add(r)?);
        *settings_map.entry((r.model.clone(), r.effort.clone())).or_insert(0) += 1;
        if r.resumed && opts.details {
            let before_input = (i > offset).then(|| rows[i - 1].fresh.saturating_add(rows[i - 1].cached));
            resumptions.push(SessionResumptionRow { turn: r.turn, before_input, fresh: r.fresh, cached: r.cached });
        }
        if let Some(tr) = per_turn.get_mut(&r.turn) { tr.add(r)?; }
    }

    let missing: Vec<u64> = per_turn.iter().filter_map(|(&t, v)| (v.responses == 0).then_some(t)).collect();
    if !missing.is_empty() {
        return Err(CoreError::InvalidState(format!("Turns without measured responses {missing:?}. Usage unknown")));
    }

    let aborted = u64::try_from(per_turn.keys().filter(|t| closes.get(t) == Some(&TurnState::Aborted)).count()).unwrap_or(u64::MAX);
    let settings = settings_map.into_iter().map(|((model, effort), responses)| SessionSettingCount { model, effort, responses }).collect();
    let turns = opts.details.then(|| {
        per_turn.into_iter().map(|(t, agg)| agg.into_row(t, closes.get(&t).map_or("open", |s| s.as_str()))).collect()
    });

    Ok(SessionUsageSummary {
        thread_id, from_turn: first, through_turn: turn, since_goal: opts.since_goal,
        last_turn: closes.get(&turn).map_or("open", |s| s.as_str()).to_owned(), aborted,
        duplicates: u64::try_from(dup_count).unwrap_or(u64::MAX),
        compactions: u64::try_from(comp_count).unwrap_or(u64::MAX),
        resumed_responses: totals.resumed_responses, resumed_fresh: totals.resumed_fresh,
        responses: totals.responses, fresh: totals.fresh, cached: totals.cached, output: totals.output,
        fresh_plus_output: totals.fresh_plus_output, total: totals.total, peak_input, settings,
        prior_interrupted_turns: (!interrupted.is_empty()).then_some(interrupted),
        turns, resumptions: opts.details.then_some(resumptions),
    })
}

fn parse_counters(raw: Option<RawCounters>) -> Result<Counters, CoreError> {
    let c = raw.ok_or_else(|| CoreError::InvalidTokenUsage("Missing input cache counter".into()))?;
    let cached = c.cached_input_tokens.ok_or_else(|| CoreError::InvalidTokenUsage("Missing input cache counter".into()))?;
    let input = c.input_tokens.ok_or_else(|| CoreError::InvalidTokenUsage("Invalid integer counter input_tokens".into()))?;
    let output = c.output_tokens.ok_or_else(|| CoreError::InvalidTokenUsage("Invalid integer counter output_tokens".into()))?;
    let total = c.total_tokens.ok_or_else(|| CoreError::InvalidTokenUsage("Invalid integer counter total_tokens".into()))?;
    if cached > input { return Err(CoreError::InvalidTokenUsage("cached_input_tokens exceed input_tokens".into())); }
    if input.checked_add(output) != Some(total) {
        return Err(CoreError::InvalidTokenUsage("Total differs from input plus output".into()));
    }
    Ok(Counters { input, cached, output, total })
}

fn sanitize_label(value: Option<&str>) -> &str {
    value
        .filter(|s| (1..=80).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
        .unwrap_or("unknown")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconciles_two_turns_with_duplicate_and_compaction() -> Result<(), CoreError> {
        let lines = [
            r#"{"type":"session_meta","payload":{"id":"thread-1"}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
            r#"{"type":"turn_context","payload":{"turn_id":"t1","model":"gpt-6.3-astra","effort":"medium"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":20,"output_tokens":10,"total_tokens":110},"last_token_usage":{"input_tokens":100,"cached_input_tokens":20,"output_tokens":10,"total_tokens":110}}}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":20,"output_tokens":10,"total_tokens":110},"last_token_usage":{"input_tokens":100,"cached_input_tokens":20,"output_tokens":10,"total_tokens":110}}}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1"}}"#,
            r#"{"type":"compacted","payload":{}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t2"}}"#,
            r#"{"type":"turn_context","payload":{"turn_id":"t2","model":"gpt-6.3-astra","effort":"high"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":250,"cached_input_tokens":70,"output_tokens":35,"total_tokens":285},"last_token_usage":{"input_tokens":150,"cached_input_tokens":50,"output_tokens":25,"total_tokens":175}}}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t2"}}"#,
        ];
        let opts = SessionMeterOpts {
            expected_thread: Some("thread-1".to_string()),
            details: true,
            ..Default::default()
        };
        let res = parse_codex_session_lines(&lines, &opts)?;
        assert_eq!(res.from_turn, 1);
        assert_eq!(res.through_turn, 2);
        assert_eq!(res.last_turn, "closed");
        assert_eq!(res.duplicates, 1);
        assert_eq!(res.compactions, 1);
        assert_eq!(res.resumed_responses, 1);
        assert_eq!(res.resumed_fresh, 100);
        assert_eq!(res.fresh, 180);
        assert_eq!(res.cached, 70);
        assert_eq!(res.output, 35);
        assert_eq!(res.total, 285);
        assert_eq!(res.peak_input, 150);
        let resumptions = res.resumptions.as_deref().ok_or_else(|| {
            CoreError::InvalidState("expected resumptions when details=true".to_string())
        })?;
        assert_eq!(resumptions.len(), 1);
        assert_eq!(resumptions[0].before_input, Some(100));
        Ok(())
    }

    #[test]
    fn rejects_delta_mismatch_and_interrupted_turn() {
        let bad_delta = [
            r#"{"type":"session_meta","payload":{"id":"t"}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":10,"total_tokens":110},"last_token_usage":{"input_tokens":90,"cached_input_tokens":0,"output_tokens":10,"total_tokens":100}}}}"#,
        ];
        assert!(parse_codex_session_lines(&bad_delta, &SessionMeterOpts::default()).is_err());

        let interrupted = [
            r#"{"type":"session_meta","payload":{"id":"t"}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":10,"total_tokens":110},"last_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":10,"total_tokens":110}}}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t2"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":150,"cached_input_tokens":0,"output_tokens":20,"total_tokens":170},"last_token_usage":{"input_tokens":50,"cached_input_tokens":0,"output_tokens":10,"total_tokens":60}}}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t2"}}"#,
        ];
        assert!(parse_codex_session_lines(&interrupted, &SessionMeterOpts::default()).is_err());
        let sliced = SessionMeterOpts {
            from_turn: Some(2),
            ..Default::default()
        };
        assert!(parse_codex_session_lines(&interrupted, &sliced).is_ok());
    }

    #[test]
    fn since_goal_slices_from_zero_goal() -> Result<(), CoreError> {
        let lines = [
            r#"{"type":"session_meta","payload":{"id":"tg"}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":50,"cached_input_tokens":0,"output_tokens":5,"total_tokens":55},"last_token_usage":{"input_tokens":50,"cached_input_tokens":0,"output_tokens":5,"total_tokens":55}}}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1"}}"#,
            r#"{"type":"event_msg","payload":{"type":"thread_goal_updated","goal":{"createdAt":100,"tokensUsed":0}}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t2"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":90,"cached_input_tokens":10,"output_tokens":15,"total_tokens":105},"last_token_usage":{"input_tokens":40,"cached_input_tokens":10,"output_tokens":10,"total_tokens":50}}}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t2"}}"#,
        ];
        let res = parse_codex_session_lines(
            &lines,
            &SessionMeterOpts {
                since_goal: true,
                ..Default::default()
            },
        )?;
        assert_eq!(res.from_turn, 2);
        assert_eq!(res.through_turn, 2);
        assert_eq!(res.total, 50);
        assert_eq!(res.fresh, 30);
        assert_eq!(res.cached, 10);
        assert_eq!(res.output, 10);
        Ok(())
    }
}
