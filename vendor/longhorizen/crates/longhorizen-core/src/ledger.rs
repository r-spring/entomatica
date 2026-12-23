//! Pure event-log projection and attempt lifecycle helpers matching `hub.py:project_attempts`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::error::CoreError;
use crate::normalize::{normalize_family_lossy, normalize_setting};
use crate::types::{
    AttemptState, Cohort, EventSeq, MilliSeconds, Risk, Role, Sources, Stage, Tokens, Verdict,
};

/// One append-only row from the SQLite `events` table.
#[derive(Debug, Clone, PartialEq)]
pub struct EventRecord {
    /// Monotonic event sequence receipt ID.
    pub seq: EventSeq,
    /// Project name (e.g., `"longhorizen"`).
    pub project: String,
    /// Task key within the project.
    pub task: String,
    /// Event kind (`import`, `measurement`, `start`, `retry`, `submit`, `review`, `correct`, etc.).
    pub kind: String,
    /// Author / session identity.
    pub actor: String,
    /// RFC 3339 timestamp when the hub received this event.
    pub received_iso: String,
    /// Idempotency request key.
    pub request: String,
    /// JSON payload dictionary.
    pub data: Value,
}

/// Projected attempt derived deterministically from a sequence of [`EventRecord`]s.
#[derive(Debug, Clone, PartialEq)]
pub struct Attempt {
    /// Sequence ID of the `start`, `retry`, or `import` event that opened this attempt.
    pub attempt: EventSeq,
    /// Task key.
    pub task: String,
    /// Cohort classification.
    pub cohort: Cohort,
    /// Attempt stage (`start`, `retry`, `comparison`, `environment`).
    pub stage: Stage,
    /// Current lifecycle state (`working`, `pending`, `reviewed`).
    pub state: AttemptState,
    /// Normalized family string.
    pub family: String,
    /// Operation label (optional for legacy records).
    pub operation: Option<String>,
    /// Complexity score (`1..=5`).
    pub complexity: u8,
    /// Difficulty score (`1..=5`).
    pub difficulty: u8,
    /// Worker role.
    pub role: Role,
    /// Source multiplicity.
    pub sources: Sources,
    /// Risk level.
    pub risk: Risk,
    /// Execution profile identifier (e.g., `"provider-defaults"`, `"offline"`, `"unknown"`).
    pub profile: String,
    /// Normalized model identifier.
    pub model: String,
    /// Normalized effort identifier.
    pub effort: String,
    /// Parent objective identifier, when linked.
    pub objective: Option<String>,
    /// SHA-256 digest of frozen input, when recorded.
    pub input_digest: Option<String>,
    /// Source group identifier, when recorded.
    pub source_group: Option<String>,
    /// Task tags (e.g., `["entomatical"]`, `["holdout"]`).
    pub tags: Vec<String>,
    /// Worker actor identity.
    pub worker: Option<String>,
    /// Reviewer actor identity.
    pub reviewer: Option<String>,
    /// Recorded review verdict, if reviewed.
    pub verdict: Option<Verdict>,
    /// Total tokens measured on this attempt.
    pub tokens: Option<Tokens>,
    /// Uncached fresh tokens measured on this attempt.
    pub fresh: Option<Tokens>,
    /// Duration measured on this attempt in milliseconds.
    pub duration: Option<MilliSeconds>,
    /// True if a critical error was flagged on review.
    pub critical: bool,
    /// True if work was reopened.
    pub reopened: bool,
    /// True if this attempt came from a compact research queue call.
    pub is_call: bool,
    /// True if this task belongs to a paired evaluation series.
    pub has_series: bool,
    /// Unix epoch seconds of `resolved_at`, when present.
    pub resolved_at_epoch: Option<i64>,
    /// Unix epoch seconds of `reviewed`, when present.
    pub reviewed_epoch: Option<i64>,
    /// Sequence ID of the `submit` or `recover` event.
    pub submission: Option<EventSeq>,
    /// Sequence ID of the latest `review` or `correct` event.
    pub review: Option<EventSeq>,
}

/// Returns `true` if the attempt is an accepted pass without critical or reopened flags.
pub const fn accepted(attempt: &Attempt) -> bool {
    matches!(attempt.verdict, Some(Verdict::Pass)) && !attempt.critical && !attempt.reopened
}

/// Returns the first scored (non-`environment`) attempt in a task history.
pub fn first_scored(history: &[Attempt]) -> Option<&Attempt> {
    history
        .iter()
        .find(|a| matches!(a.verdict, Some(v) if v.is_scored()))
}

/// Returns `true` if the attempt is marked as a holdout task.
pub fn is_holdout(attempt: &Attempt) -> bool {
    attempt.tags.iter().any(|t| t == "holdout")
}

/// Filters live, unpaired, unreviewed pending submissions.
pub fn pending_live(attempts: &[Attempt]) -> Vec<&Attempt> {
    let paired: BTreeSet<&str> = attempts
        .iter()
        .filter(|a| a.has_series)
        .map(|a| a.task.as_str())
        .collect();
    attempts
        .iter()
        .filter(|a| {
            a.cohort == Cohort::Live
                && !paired.contains(a.task.as_str())
                && a.state == AttemptState::Pending
        })
        .collect()
}

/// Parses an RFC 3339 timestamp with explicit timezone offset into Unix epoch seconds.
pub fn parse_rfc3339_epoch_secs(raw: &str) -> Option<i64> {
    OffsetDateTime::parse(raw.trim(), &Rfc3339)
        .ok()
        .map(OffsetDateTime::unix_timestamp)
}

#[derive(Clone)]
struct TaskClass {
    family: String,
    operation: Option<String>,
    complexity: u8,
    difficulty: u8,
    role: Role,
    sources: Sources,
    risk: Risk,
    objective: Option<String>,
    input_digest: Option<String>,
    source_group: Option<String>,
    tags: Vec<String>,
}

/// Projects an ordered sequence of [`EventRecord`]s into [`Attempt`] records.
pub fn project_attempts(events: &[EventRecord]) -> Result<Vec<Attempt>, CoreError> {
    let mut attempts: Vec<Attempt> = Vec::new();
    let mut by_seq: BTreeMap<i64, usize> = BTreeMap::new();
    let mut by_request: BTreeMap<String, usize> = BTreeMap::new();
    let mut classes: BTreeMap<String, TaskClass> = BTreeMap::new();

    for ev in events {
        if ev.kind == "archive" {
            continue;
        }
        let d = ev.data.as_object().ok_or_else(|| {
            CoreError::InvalidState(format!("event {} payload not object", ev.seq.get()))
        })?;

        if ev.kind == "measurement" {
            let target_idx = d
                .get("ref")
                .and_then(|v| {
                    v.as_i64()
                        .and_then(|n| by_seq.get(&n).copied())
                        .or_else(|| v.as_str().and_then(|s| by_request.get(s).copied()))
                })
                .ok_or_else(|| {
                    CoreError::InvalidState(format!("measurement {} missing ref", ev.seq.get()))
                })?;
            let att = attempts.get_mut(target_idx).ok_or_else(|| {
                CoreError::InvalidState("measurement index out of bounds".to_string())
            })?;
            if let Some(orig) = d.get("original").and_then(Value::as_i64)
                && (att.task != ev.task || att.attempt.get() != orig)
            {
                return Err(CoreError::InvalidState(
                    "measurement belongs to another original".to_string(),
                ));
            }
            apply_usage_patch(att, d);
            continue;
        }

        if ev.kind == "import" {
            let cohort = d
                .get("cohort")
                .and_then(Value::as_str)
                .and_then(Cohort::parse_str)
                .unwrap_or(Cohort::Production);
            let verdict = d
                .get("verdict")
                .and_then(Value::as_str)
                .and_then(Verdict::parse_str);
            let (model, effort) = normalize_setting(
                d.get("model").and_then(Value::as_str).unwrap_or("unknown"),
                d.get("effort").and_then(Value::as_str).unwrap_or("unknown"),
            );
            let family = normalize_family_lossy(
                d.get("family").and_then(Value::as_str).unwrap_or("general"),
            );
            let att = Attempt {
                attempt: ev.seq,
                task: ev.task.clone(),
                cohort,
                stage: Stage::Start,
                state: AttemptState::Reviewed,
                family,
                operation: d
                    .get("operation")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                complexity: u8_field(d, "complexity").unwrap_or(0),
                difficulty: u8_field(d, "difficulty").unwrap_or(0),
                role: opt_role(d, "role"),
                sources: opt_sources(d, "sources"),
                risk: opt_risk(d, "risk"),
                profile: d
                    .get("profile")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                model,
                effort,
                objective: d
                    .get("objective")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                input_digest: d
                    .get("input_digest")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                source_group: d
                    .get("source_group")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                tags: string_vec(d, "tags"),
                worker: None,
                reviewer: Some("ledger".to_string()),
                verdict,
                tokens: u64_field(d, "tokens").map(Tokens::new),
                fresh: u64_field(d, "fresh").map(Tokens::new),
                duration: duration_field(d, "seconds"),
                critical: bool_field(d, "critical"),
                reopened: bool_field(d, "reopened"),
                is_call: false,
                has_series: false,
                resolved_at_epoch: d
                    .get("resolved_at")
                    .and_then(Value::as_str)
                    .and_then(parse_rfc3339_epoch_secs),
                reviewed_epoch: d
                    .get("reviewed")
                    .and_then(Value::as_str)
                    .and_then(parse_rfc3339_epoch_secs),
                submission: None,
                review: None,
            };
            if let Some(recheck_key) = d.get("recheck").and_then(Value::as_str)
                && let Some(&prior_idx) = by_request.get(recheck_key)
                && let Some(prior_att) = attempts.get_mut(prior_idx)
            {
                prior_att.verdict = Some(Verdict::Environment);
            }
            let idx = attempts.len();
            attempts.push(att);
            by_seq.insert(ev.seq.get(), idx);
            by_request.insert(ev.request.clone(), idx);
            continue;
        }

        if ev.kind == "start" || ev.kind == "retry" {
            let cls = if ev.kind == "start" {
                let c = TaskClass {
                    family: normalize_family_lossy(
                        d.get("family").and_then(Value::as_str).unwrap_or("general"),
                    ),
                    operation: d
                        .get("operation")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    complexity: u8_field(d, "complexity").unwrap_or(0),
                    difficulty: u8_field(d, "difficulty").unwrap_or(0),
                    role: opt_role(d, "role"),
                    sources: opt_sources(d, "sources"),
                    risk: opt_risk(d, "risk"),
                    objective: d
                        .get("objective")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    input_digest: d
                        .get("input_digest")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    source_group: d
                        .get("source_group")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    tags: string_vec(d, "tags"),
                };
                classes.insert(ev.task.clone(), c.clone());
                c
            } else {
                classes.get(&ev.task).cloned().ok_or_else(|| {
                    CoreError::InvalidState(format!("retry {} without prior start", ev.seq.get()))
                })?
            };
            let is_call = d
                .get("call")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            let has_series = d
                .get("series")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            let separate_workers = ev.kind == "start" && bool_field(d, "separate_workers");
            let (model, effort) = normalize_setting(
                d.get("model").and_then(Value::as_str).unwrap_or("unknown"),
                d.get("effort").and_then(Value::as_str).unwrap_or("unknown"),
            );
            let att = Attempt {
                attempt: ev.seq,
                task: ev.task.clone(),
                cohort: if is_call {
                    Cohort::Research
                } else {
                    Cohort::Live
                },
                stage: Stage::Start,
                state: AttemptState::Working,
                family: cls.family,
                operation: d
                    .get("operation")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .or(cls.operation),
                complexity: u8_field(d, "complexity").unwrap_or(cls.complexity),
                difficulty: u8_field(d, "difficulty").unwrap_or(cls.difficulty),
                role: if d.contains_key("role") {
                    opt_role(d, "role")
                } else {
                    cls.role
                },
                sources: if d.contains_key("sources") {
                    opt_sources(d, "sources")
                } else {
                    cls.sources
                },
                risk: if d.contains_key("risk") {
                    opt_risk(d, "risk")
                } else {
                    cls.risk
                },
                profile: d
                    .get("profile")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                model,
                effort,
                objective: d
                    .get("objective")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .or(cls.objective),
                input_digest: d
                    .get("input_digest")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .or(cls.input_digest),
                source_group: d
                    .get("source_group")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .or(cls.source_group),
                tags: if d.contains_key("tags") {
                    string_vec(d, "tags")
                } else {
                    cls.tags
                },
                worker: if separate_workers {
                    None
                } else {
                    Some(ev.actor.clone())
                },
                reviewer: None,
                verdict: None,
                tokens: None,
                fresh: None,
                duration: None,
                critical: false,
                reopened: false,
                is_call,
                has_series,
                resolved_at_epoch: d
                    .get("resolved_at")
                    .and_then(Value::as_str)
                    .and_then(parse_rfc3339_epoch_secs),
                reviewed_epoch: None,
                submission: None,
                review: None,
            };
            let idx = attempts.len();
            attempts.push(att);
            by_seq.insert(ev.seq.get(), idx);
            continue;
        }

        let target_ref = d.get("ref").and_then(Value::as_i64).ok_or_else(|| {
            CoreError::InvalidState(format!("event {} missing numeric ref", ev.seq.get()))
        })?;
        let target_idx = by_seq.get(&target_ref).copied().ok_or_else(|| {
            CoreError::InvalidState(format!("event {} unknown ref {target_ref}", ev.seq.get()))
        })?;
        by_seq.insert(ev.seq.get(), target_idx);
        let att = attempts
            .get_mut(target_idx)
            .ok_or_else(|| CoreError::InvalidState("attempt index out of bounds".to_string()))?;

        match ev.kind.as_str() {
            "claim" => {
                att.worker = Some(ev.actor.clone());
            }
            "release" => {
                att.worker = None;
            }
            "submit" | "recover" => {
                apply_usage_patch(att, d);
                att.submission = Some(ev.seq);
                att.state = AttemptState::Pending;
            }
            "review" | "correct" => {
                let verdict = d
                    .get("verdict")
                    .and_then(Value::as_str)
                    .and_then(Verdict::parse_str)
                    .ok_or_else(|| {
                        CoreError::InvalidState(format!("review {} invalid verdict", ev.seq.get()))
                    })?;
                att.verdict = Some(verdict);
                att.review = Some(ev.seq);
                att.state = AttemptState::Reviewed;
                att.reviewer = Some(ev.actor.clone());
                att.reviewed_epoch = parse_rfc3339_epoch_secs(&ev.received_iso);
                if d.contains_key("critical") && !d.get("critical").is_some_and(Value::is_null) {
                    att.critical = bool_field(d, "critical");
                }
                if d.contains_key("reopened") && !d.get("reopened").is_some_and(Value::is_null) {
                    att.reopened = bool_field(d, "reopened");
                }
            }
            _ => {}
        }
    }

    // Assign attempt stages matching hub.py:project_attempts.
    let mut seen: BTreeSet<(Cohort, String)> = BTreeSet::new();
    for att in &mut attempts {
        if matches!(
            att.cohort,
            Cohort::Matched | Cohort::Historical | Cohort::Eligible
        ) {
            att.stage = Stage::Comparison;
        } else if att.verdict == Some(Verdict::Environment) {
            att.stage = Stage::Environment;
        } else {
            let key = (att.cohort, att.task.clone());
            att.stage = if seen.contains(&key) {
                Stage::Retry
            } else {
                Stage::Start
            };
            if att.verdict.is_some() {
                seen.insert(key);
            }
        }
    }

    Ok(attempts)
}

fn apply_usage_patch(att: &mut Attempt, d: &serde_json::Map<String, Value>) {
    if let Some(t) = u64_field(d, "tokens") {
        att.tokens = Some(Tokens::new(t));
    }
    if let Some(f) = u64_field(d, "fresh") {
        att.fresh = Some(Tokens::new(f));
    }
    if let Some(dur) = duration_field(d, "seconds") {
        att.duration = Some(dur);
    }
    if let Some(m) = d.get("model").and_then(Value::as_str)
        && let Some(e) = d
            .get("effort")
            .and_then(Value::as_str)
            .or(Some(att.effort.as_str()))
    {
        let (nm, ne) = normalize_setting(m, e);
        att.model = nm;
        att.effort = ne;
    } else if let Some(e) = d.get("effort").and_then(Value::as_str) {
        let (nm, ne) = normalize_setting(&att.model, e);
        att.model = nm;
        att.effort = ne;
    }
}

fn u64_field(d: &serde_json::Map<String, Value>, key: &str) -> Option<u64> {
    d.get(key).and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
    })
}

fn u8_field(d: &serde_json::Map<String, Value>, key: &str) -> Option<u8> {
    u64_field(d, key).and_then(|v| u8::try_from(v).ok())
}

fn bool_field(d: &serde_json::Map<String, Value>, key: &str) -> bool {
    d.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn duration_field(d: &serde_json::Map<String, Value>, key: &str) -> Option<MilliSeconds> {
    let v = d.get(key)?;
    if let Some(u) = v.as_u64() {
        return MilliSeconds::from_secs(u).ok();
    }
    if let Some(s) = v.as_str() {
        return MilliSeconds::from_seconds_str(s).ok();
    }
    if v.is_number() {
        return MilliSeconds::from_seconds_str(&v.to_string()).ok();
    }
    None
}

fn opt_role(d: &serde_json::Map<String, Value>, key: &str) -> Role {
    d.get(key)
        .and_then(Value::as_str)
        .and_then(Role::parse_str)
        .unwrap_or(Role::Unknown)
}

fn opt_sources(d: &serde_json::Map<String, Value>, key: &str) -> Sources {
    d.get(key)
        .and_then(Value::as_str)
        .and_then(Sources::parse_str)
        .unwrap_or(Sources::Unknown)
}

fn opt_risk(d: &serde_json::Map<String, Value>, key: &str) -> Risk {
    d.get(key)
        .and_then(Value::as_str)
        .and_then(Risk::parse_str)
        .unwrap_or(Risk::Unknown)
}

fn string_vec(d: &serde_json::Map<String, Value>, key: &str) -> Vec<String> {
    d.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}
