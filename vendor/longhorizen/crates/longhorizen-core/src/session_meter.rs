//! Pure turn-reconciled Codex JSONL session usage meter matching `hub_io.py:session_usage_report`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::CoreError;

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Counters {
    input: u64,
    cached: u64,
    output: u64,
    total: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnState {
    Closed,
    Aborted,
    Interrupted,
}

impl TurnState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Aborted => "aborted",
            Self::Interrupted => "interrupted",
        }
    }
}

struct Reading {
    turn: u64,
    model: String,
    effort: String,
    fresh: u64,
    cached: u64,
    output: u64,
    resumed: bool,
}

/// Parses and reconciles Codex JSONL rollout lines matching `hub_io.py:session_usage_report`.
pub fn parse_codex_session_lines(
    lines: &[&str],
    opts: &SessionMeterOpts,
) -> Result<SessionUsageSummary, CoreError> {
    let mut previous = Counters::default();
    let mut rows: Vec<Reading> = Vec::new();
    let mut closes: BTreeMap<u64, TurnState> = BTreeMap::new();
    let mut goals: BTreeMap<i64, (usize, Option<u64>, u64, usize, usize)> = BTreeMap::new();
    let mut repeats: Vec<u64> = Vec::new();
    let mut compactions: Vec<(u64, usize)> = Vec::new();
    let mut identity: Option<String> = None;
    let mut active: Option<String> = None;
    let mut started: BTreeSet<String> = BTreeSet::new();
    let mut model = "unknown".to_string();
    let mut effort = "unknown".to_string();
    let mut turn = 0u64;
    let mut malformed = 0u64;
    let mut unmetered = 0u64;
    let mut after_compaction = false;

    for (idx, line) in lines.iter().enumerate() {
        let lineno = idx.saturating_add(1);
        let Ok(ev) = serde_json::from_str::<Value>(line) else {
            malformed = malformed.saturating_add(1);
            continue;
        };
        let Some(obj) = ev.as_object() else {
            malformed = malformed.saturating_add(1);
            continue;
        };
        let Some(kind) = obj.get("type").and_then(Value::as_str) else {
            malformed = malformed.saturating_add(1);
            continue;
        };
        if kind == "compacted" {
            compactions.push((turn, rows.len()));
            after_compaction = true;
            continue;
        }
        if !matches!(kind, "session_meta" | "turn_context" | "event_msg") {
            continue;
        }
        let Some(data) = obj.get("payload").and_then(Value::as_object) else {
            malformed = malformed.saturating_add(1);
            continue;
        };

        if kind == "session_meta" {
            let Some(id) = data
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return Err(CoreError::InvalidState(
                    "Mixed or mismatched Codex session metadata".to_string(),
                ));
            };
            let matches_expected = opts.expected_thread.as_deref().is_none_or(|exp| id == exp);
            if identity.is_some() || !matches_expected {
                return Err(CoreError::InvalidState(
                    "Mixed or mismatched Codex session metadata".to_string(),
                ));
            }
            identity = Some(id.to_string());
        } else if kind == "turn_context" {
            if let Some(cur) = active.as_deref()
                && data.get("turn_id").and_then(Value::as_str) == Some(cur)
            {
                model = sanitize_label(data.get("model")).to_string();
                effort = sanitize_label(data.get("effort")).to_string();
            }
        } else {
            let msg = data.get("type").and_then(Value::as_str).unwrap_or("");
            match msg {
                "task_started" => {
                    let Some(new_id) = data
                        .get("turn_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        return Err(CoreError::InvalidState(format!(
                            "Missing session header or overlapping turns at line {lineno}"
                        )));
                    };
                    if identity.is_none() || started.contains(new_id) {
                        return Err(CoreError::InvalidState(format!(
                            "Missing session header or overlapping turns at line {lineno}"
                        )));
                    }
                    if active.is_some() {
                        closes.insert(turn, TurnState::Interrupted);
                    }
                    started.insert(new_id.to_string());
                    active = Some(new_id.to_string());
                    turn = turn.saturating_add(1);
                    model = "unknown".to_string();
                    effort = "unknown".to_string();
                }
                "task_complete" | "turn_aborted" => {
                    let tid = data.get("turn_id").and_then(Value::as_str);
                    if active.is_none() || tid != active.as_deref() {
                        return Err(CoreError::InvalidState(format!(
                            "Unmatched turn boundary at line {lineno}"
                        )));
                    }
                    closes.insert(
                        turn,
                        if msg == "task_complete" {
                            TurnState::Closed
                        } else {
                            TurnState::Aborted
                        },
                    );
                    active = None;
                    if opts.through_turn == Some(turn) {
                        break;
                    }
                }
                "thread_goal_updated" => {
                    if let Some(goal) = data.get("goal").and_then(Value::as_object)
                        && let Some(created_at) = goal.get("createdAt").and_then(Value::as_i64)
                    {
                        let used = goal.get("tokensUsed").and_then(Value::as_u64);
                        let start_turn = if active.is_some() {
                            turn
                        } else {
                            turn.saturating_add(1)
                        };
                        goals.entry(created_at).or_insert((
                            rows.len(),
                            used,
                            start_turn,
                            repeats.len(),
                            compactions.len(),
                        ));
                    }
                }
                "token_count" => {
                    let Some(info) = data.get("info").and_then(Value::as_object) else {
                        unmetered = unmetered.saturating_add(1);
                        continue;
                    };
                    let total = parse_counters(info.get("total_token_usage"))?;
                    if total == previous {
                        repeats.push(turn);
                        continue;
                    }
                    let delta = Counters {
                        input: total.input.checked_sub(previous.input).ok_or_else(|| {
                            CoreError::InvalidState(format!(
                                "Counter gap, reset or missing turn at line {lineno}. Usage unknown"
                            ))
                        })?,
                        cached: total.cached.checked_sub(previous.cached).ok_or_else(|| {
                            CoreError::InvalidState(format!(
                                "Counter gap, reset or missing turn at line {lineno}. Usage unknown"
                            ))
                        })?,
                        output: total.output.checked_sub(previous.output).ok_or_else(|| {
                            CoreError::InvalidState(format!(
                                "Counter gap, reset or missing turn at line {lineno}. Usage unknown"
                            ))
                        })?,
                        total: total.total.checked_sub(previous.total).ok_or_else(|| {
                            CoreError::InvalidState(format!(
                                "Counter gap, reset or missing turn at line {lineno}. Usage unknown"
                            ))
                        })?,
                    };
                    let last = parse_counters(info.get("last_token_usage"))?;
                    if active.is_none() || delta != last {
                        return Err(CoreError::InvalidState(format!(
                            "Counter gap, reset or missing turn at line {lineno}. Usage unknown"
                        )));
                    }
                    let fresh = delta.input.checked_sub(delta.cached).ok_or_else(|| {
                        CoreError::InvalidTokenUsage(
                            "cached_input_tokens exceed input_tokens".to_string(),
                        )
                    })?;
                    rows.push(Reading {
                        turn,
                        model: model.clone(),
                        effort: effort.clone(),
                        fresh,
                        cached: delta.cached,
                        output: delta.output,
                        resumed: after_compaction,
                    });
                    previous = total;
                    after_compaction = false;
                }
                _ => {}
            }
        }
    }

    if malformed > 0 || unmetered > 0 {
        return Err(CoreError::InvalidState(format!(
            "Usage unknown. Malformed lines {malformed}, readings without counters {unmetered}"
        )));
    }
    if let Some(target) = opts.through_turn
        && !closes.contains_key(&target)
    {
        return Err(CoreError::InvalidState(
            "Requested turn has not closed in this recording".to_string(),
        ));
    }
    let Some(thread_id) = identity else {
        return Err(CoreError::InvalidState(
            "No reconciled Codex token readings. Usage unknown".to_string(),
        ));
    };
    if rows.is_empty() {
        return Err(CoreError::InvalidState(
            "No reconciled Codex token readings. Usage unknown".to_string(),
        ));
    }

    let (offset, first, dup_count, comp_count) = if opts.since_goal {
        if opts.from_turn.is_some() {
            return Err(CoreError::InvalidState(
                "Use --since-goal only for a recorded goal with no --from-turn".to_string(),
            ));
        }
        let Some(&(off, used, start_turn, pr, pc)) = goals.values().next_back() else {
            return Err(CoreError::InvalidState(
                "Use --since-goal only for a recorded goal with no --from-turn".to_string(),
            ));
        };
        if used != Some(0) {
            return Err(CoreError::InvalidState(
                "Initial goal counter unavailable. Select an explicit turn range".to_string(),
            ));
        }
        (
            off,
            start_turn,
            repeats.len().saturating_sub(pr),
            compactions.len().saturating_sub(pc),
        )
    } else {
        let f = opts.from_turn.unwrap_or(1);
        let off = rows.iter().position(|r| r.turn >= f).unwrap_or(rows.len());
        let dc = repeats.iter().filter(|&&t| t >= f).count();
        let cc = compactions.iter().filter(|&&(_, i)| i >= off).count();
        (off, f, dc, cc)
    };

    let interrupted: Vec<u64> = closes
        .iter()
        .filter_map(|(&t, &st)| (st == TurnState::Interrupted).then_some(t))
        .collect();
    if let Some(&last_int) = interrupted.last()
        && first <= last_int
    {
        return Err(CoreError::InvalidState(format!(
            "Missing closing event for turn {last_int}. Usage unknown. Select --from-turn {} or later for a separate reading",
            last_int.saturating_add(1)
        )));
    }
    if offset >= rows.len() {
        return Err(CoreError::InvalidState(
            "No measured responses in the selected range".to_string(),
        ));
    }

    let mut per_turn: BTreeMap<u64, SessionTurnRow> = BTreeMap::new();
    for t in first..=turn {
        let state = closes.get(&t).map_or("open", |s| s.as_str()).to_string();
        per_turn.insert(
            t,
            SessionTurnRow {
                turn: t,
                state,
                responses: 0,
                fresh: 0,
                cached: 0,
                output: 0,
                fresh_plus_output: 0,
                total: 0,
                resumed_responses: 0,
                resumed_fresh: 0,
            },
        );
    }

    let mut settings_map: BTreeMap<(String, String), u64> = BTreeMap::new();
    let mut peak_input = 0u64;
    let mut sum_responses = 0u64;
    let mut sum_fresh = 0u64;
    let mut sum_cached = 0u64;
    let mut sum_output = 0u64;
    let mut sum_fpo = 0u64;
    let mut sum_total = 0u64;
    let mut sum_resumed_resp = 0u64;
    let mut sum_resumed_fresh = 0u64;
    let mut resumptions: Vec<SessionResumptionRow> = Vec::new();

    for i in offset..rows.len() {
        let r = &rows[i];
        let fpo = r
            .fresh
            .checked_add(r.output)
            .ok_or(CoreError::Overflow("session_meter::fresh_plus_output"))?;
        let tot = fpo
            .checked_add(r.cached)
            .ok_or(CoreError::Overflow("session_meter::total"))?;
        let inp = r
            .fresh
            .checked_add(r.cached)
            .ok_or(CoreError::Overflow("session_meter::input"))?;
        peak_input = peak_input.max(inp);

        *settings_map
            .entry((r.model.clone(), r.effort.clone()))
            .or_insert(0) += 1;

        sum_responses = sum_responses.saturating_add(1);
        sum_fresh = sum_fresh
            .checked_add(r.fresh)
            .ok_or(CoreError::Overflow("session_meter::fresh"))?;
        sum_cached = sum_cached
            .checked_add(r.cached)
            .ok_or(CoreError::Overflow("session_meter::cached"))?;
        sum_output = sum_output
            .checked_add(r.output)
            .ok_or(CoreError::Overflow("session_meter::output"))?;
        sum_fpo = sum_fpo
            .checked_add(fpo)
            .ok_or(CoreError::Overflow("session_meter::fpo"))?;
        sum_total = sum_total
            .checked_add(tot)
            .ok_or(CoreError::Overflow("session_meter::total"))?;
        if r.resumed {
            sum_resumed_resp = sum_resumed_resp.saturating_add(1);
            sum_resumed_fresh = sum_resumed_fresh
                .checked_add(r.fresh)
                .ok_or(CoreError::Overflow("session_meter::resumed_fresh"))?;
            if opts.details {
                let before_input = if i > offset {
                    let prev = &rows[i - 1];
                    Some(prev.fresh.saturating_add(prev.cached))
                } else {
                    None
                };
                resumptions.push(SessionResumptionRow {
                    turn: r.turn,
                    before_input,
                    fresh: r.fresh,
                    cached: r.cached,
                });
            }
        }
        if let Some(tr) = per_turn.get_mut(&r.turn) {
            tr.responses = tr.responses.saturating_add(1);
            tr.fresh = tr.fresh.saturating_add(r.fresh);
            tr.cached = tr.cached.saturating_add(r.cached);
            tr.output = tr.output.saturating_add(r.output);
            tr.fresh_plus_output = tr.fresh_plus_output.saturating_add(fpo);
            tr.total = tr.total.saturating_add(tot);
            if r.resumed {
                tr.resumed_responses = tr.resumed_responses.saturating_add(1);
                tr.resumed_fresh = tr.resumed_fresh.saturating_add(r.fresh);
            }
        }
    }

    let missing: Vec<u64> = per_turn
        .iter()
        .filter_map(|(&t, v)| (v.responses == 0).then_some(t))
        .collect();
    if !missing.is_empty() {
        return Err(CoreError::InvalidState(format!(
            "Turns without measured responses {missing:?}. Usage unknown"
        )));
    }

    let aborted = u64::try_from(
        per_turn
            .keys()
            .filter(|t| closes.get(t) == Some(&TurnState::Aborted))
            .count(),
    )
    .unwrap_or(u64::MAX);
    let settings = settings_map
        .into_iter()
        .map(|((model, effort), responses)| SessionSettingCount {
            model,
            effort,
            responses,
        })
        .collect();

    Ok(SessionUsageSummary {
        thread_id,
        from_turn: first,
        through_turn: turn,
        since_goal: opts.since_goal,
        last_turn: closes.get(&turn).map_or("open", |s| s.as_str()).to_string(),
        aborted,
        duplicates: u64::try_from(dup_count).unwrap_or(u64::MAX),
        compactions: u64::try_from(comp_count).unwrap_or(u64::MAX),
        resumed_responses: sum_resumed_resp,
        resumed_fresh: sum_resumed_fresh,
        responses: sum_responses,
        fresh: sum_fresh,
        cached: sum_cached,
        output: sum_output,
        fresh_plus_output: sum_fpo,
        total: sum_total,
        peak_input,
        settings,
        prior_interrupted_turns: (!interrupted.is_empty()).then_some(interrupted),
        turns: opts.details.then(|| per_turn.into_values().collect()),
        resumptions: opts.details.then_some(resumptions),
    })
}

fn parse_counters(value: Option<&Value>) -> Result<Counters, CoreError> {
    let Some(map) = value.and_then(Value::as_object) else {
        return Err(CoreError::InvalidTokenUsage(
            "Missing input cache counter".to_string(),
        ));
    };
    if !map.contains_key("cached_input_tokens") {
        return Err(CoreError::InvalidTokenUsage(
            "Missing input cache counter".to_string(),
        ));
    }
    let input = require_u64(map, "input_tokens")?;
    let cached = require_u64(map, "cached_input_tokens")?;
    let output = require_u64(map, "output_tokens")?;
    let total = require_u64(map, "total_tokens")?;
    if cached > input {
        return Err(CoreError::InvalidTokenUsage(
            "cached_input_tokens exceed input_tokens".to_string(),
        ));
    }
    if input.checked_add(output) != Some(total) {
        return Err(CoreError::InvalidTokenUsage(
            "Total differs from input plus output".to_string(),
        ));
    }
    Ok(Counters {
        input,
        cached,
        output,
        total,
    })
}

fn require_u64(map: &Map<String, Value>, key: &str) -> Result<u64, CoreError> {
    map.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| CoreError::InvalidTokenUsage(format!("Invalid integer counter {key}")))
}

fn sanitize_label(value: Option<&Value>) -> &str {
    let Some(s) = value.and_then(Value::as_str) else {
        return "unknown";
    };
    if (1..=80).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        s
    } else {
        "unknown"
    }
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
