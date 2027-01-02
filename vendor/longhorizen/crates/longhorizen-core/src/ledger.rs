//! Pure event-log projection and attempt lifecycle helpers matching `hub.py:project_attempts`.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::{Map, Value};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::longhorizen_core::error::CoreError;
use crate::longhorizen_core::normalize::{normalize_family_lossy, normalize_setting};
use crate::longhorizen_core::types::{
    AttemptState, Cohort, EventSeq, MilliSeconds, Risk, Role, Sources, Stage, Tokens, Verdict,
};
use crate::longhorizen_core::util::JsonExt;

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
#[derive(Debug, Clone, PartialEq, Serialize)]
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
    #[serde(rename = "duration_ms")]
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
    history.iter().find(|a| matches!(a.verdict, Some(v) if v.is_scored()))
}

/// Returns `true` if the attempt is marked as a holdout task (via `tags` or `split == "holdout"`).
pub fn is_holdout(attempt: &Attempt) -> bool {
    attempt.tags.iter().any(|t| t == "holdout")
}

/// Filters live, unpaired, unreviewed pending submissions.
pub fn pending_live(attempts: &[Attempt]) -> Vec<&Attempt> {
    let paired: BTreeSet<&str> = attempts.iter().filter(|a| a.has_series).map(|a| a.task.as_str()).collect();
    attempts
        .iter()
        .filter(|a| a.cohort == Cohort::Live && !paired.contains(a.task.as_str()) && a.state == AttemptState::Pending)
        .collect()
}

/// Parses an RFC 3339 timestamp with explicit timezone offset into Unix epoch seconds.
pub fn parse_rfc3339_epoch_secs(raw: &str) -> Option<i64> {
    OffsetDateTime::parse(raw.trim(), &Rfc3339).ok().map(OffsetDateTime::unix_timestamp)
}

fn build_attempt(
    ev: &EventRecord,
    d: &Map<String, Value>,
    cohort: Cohort,
    base: Option<(&Attempt, bool)>,
) -> (Attempt, bool) {
    let prev = base.map(|(a, _)| a);
    let split_holdout = d.opt_str("split").map_or_else(|| base.is_some_and(|(_, sh)| sh), |s| s == "holdout");
    let mut tags = if d.contains_key("tags") {
        d.str_vec("tags")
    } else {
        prev.map_or_else(Vec::new, |b| b.tags.clone())
    };
    if split_holdout && !tags.iter().any(|t| t == "holdout") {
        tags.push("holdout".to_string());
    }
    let opt_s = |k: &str, f: fn(&Attempt) -> Option<&str>| {
        d.opt_str(k).map(str::to_owned).or_else(|| prev.and_then(f).map(str::to_owned))
    };
    let (model, effort) = normalize_setting(
        d.opt_str("model").unwrap_or("unknown"),
        d.opt_str("effort").unwrap_or("unknown"),
    );
    let att = Attempt {
        attempt: ev.seq,
        task: ev.task.clone(),
        cohort,
        stage: Stage::Start,
        state: AttemptState::Working,
        family: d.opt_str("family").map(normalize_family_lossy)
            .unwrap_or_else(|| prev.map_or_else(|| normalize_family_lossy("general"), |b| b.family.clone())),
        operation: opt_s("operation", |b| b.operation.as_deref()),
        complexity: u8_field(d, "complexity").unwrap_or_else(|| prev.map_or(0, |b| b.complexity)),
        difficulty: u8_field(d, "difficulty").unwrap_or_else(|| prev.map_or(0, |b| b.difficulty)),
        role: if d.contains_key("role") {
            d.opt_str("role").and_then(Role::parse_str).unwrap_or(Role::Unknown)
        } else { prev.map_or(Role::Unknown, |b| b.role) },
        sources: if d.contains_key("sources") {
            d.opt_str("sources").and_then(Sources::parse_str).unwrap_or(Sources::Unknown)
        } else { prev.map_or(Sources::Unknown, |b| b.sources) },
        risk: if d.contains_key("risk") {
            d.opt_str("risk").and_then(Risk::parse_str).unwrap_or(Risk::Unknown)
        } else { prev.map_or(Risk::Unknown, |b| b.risk) },
        profile: d.opt_str("profile").map(str::to_owned)
            .unwrap_or_else(|| prev.map_or_else(|| "unknown".to_string(), |b| b.profile.clone())),
        model,
        effort,
        objective: opt_s("objective", |b| b.objective.as_deref()),
        input_digest: opt_s("input_digest", |b| b.input_digest.as_deref()),
        source_group: opt_s("source_group", |b| b.source_group.as_deref()),
        tags,
        worker: None, reviewer: None, verdict: None, tokens: None, fresh: None, duration: None,
        critical: false, reopened: false, is_call: false,
        has_series: d.opt_str("series").map_or_else(|| prev.is_some_and(|b| b.has_series), |s| !s.is_empty()),
        resolved_at_epoch: d.opt_str("resolved_at").and_then(parse_rfc3339_epoch_secs),
        reviewed_epoch: None, submission: None, review: None,
    };
    (att, split_holdout)
}

/// Projects an ordered sequence of [`EventRecord`]s into [`Attempt`] records.
pub fn project_attempts(events: &[EventRecord]) -> Result<Vec<Attempt>, CoreError> {
    let mut attempts: Vec<Attempt> = Vec::new();
    let mut by_seq: BTreeMap<i64, usize> = BTreeMap::new();
    let mut by_request: BTreeMap<String, usize> = BTreeMap::new();
    let mut starts: BTreeMap<String, (usize, bool)> = BTreeMap::new();

    for ev in events {
        if ev.kind == "archive" { continue; }
        let d = ev.data.as_object().ok_or_else(|| CoreError::InvalidState(format!("event {} payload not object", ev.seq.get())))?;

        match ev.kind.as_str() {
            "measurement" => {
                let target_idx = d.get("ref").and_then(|v| {
                    v.as_i64().and_then(|n| by_seq.get(&n).copied())
                        .or_else(|| v.as_str().and_then(|s| by_request.get(s).copied()))
                }).ok_or_else(|| CoreError::InvalidState(format!("measurement {} missing ref", ev.seq.get())))?;
                let att: &mut Attempt = attempts.get_mut(target_idx).ok_or_else(|| CoreError::InvalidState("measurement index out of bounds".into()))?;
                if d.i64("original").is_some_and(|orig| att.task != ev.task || att.attempt.get() != orig) {
                    return Err(CoreError::InvalidState("measurement belongs to another original".into()));
                }
                apply_usage_patch(att, d);
            }
            "import" => {
                let cohort = d.opt_str("cohort").and_then(Cohort::parse_str).unwrap_or(Cohort::Production);
                let (mut att, _) = build_attempt(ev, d, cohort, None);
                att.state = AttemptState::Reviewed;
                att.reviewer = Some("ledger".to_string());
                att.has_series = false;
                att.verdict = d.opt_str("verdict").and_then(Verdict::parse_str);
                att.tokens = d.u64("tokens").map(Tokens::new);
                att.fresh = d.u64("fresh").map(Tokens::new);
                att.duration = duration_field(d, "seconds");
                att.critical = d.bool("critical");
                att.reopened = d.bool("reopened");
                att.reviewed_epoch = d.opt_str("reviewed").and_then(parse_rfc3339_epoch_secs);
                if let Some(prior) = d.opt_str("recheck")
                    .and_then(|key| by_request.get(key))
                    .and_then(|&idx| attempts.get_mut(idx))
                {
                    prior.verdict = Some(Verdict::Environment);
                }
                let idx = attempts.len();
                attempts.push(att);
                by_seq.insert(ev.seq.get(), idx);
                by_request.insert(ev.request.clone(), idx);
            }
            "start" | "retry" => {
                let base = if ev.kind == "retry" {
                    let &(idx, sh) = starts.get(&ev.task).ok_or_else(|| CoreError::InvalidState(format!("retry {} without prior start", ev.seq.get())))?;
                    Some((&attempts[idx], sh))
                } else { None };
                let is_call = d.opt_str("call").map_or_else(
                    || base.is_some_and(|(b, _)| b.is_call),
                    |s| !s.is_empty(),
                );
                let (mut att, split_holdout) = build_attempt(ev, d, if is_call { Cohort::Research } else { Cohort::Live }, base);
                att.is_call = is_call;
                if !(ev.kind == "start" && d.bool("separate_workers")) {
                    att.worker = Some(ev.actor.clone());
                }
                let idx = attempts.len();
                attempts.push(att);
                by_seq.insert(ev.seq.get(), idx);
                if ev.kind == "start" { starts.insert(ev.task.clone(), (idx, split_holdout)); }
            }
            other => {
                let target_ref = d.i64("ref").ok_or_else(|| CoreError::InvalidState(format!("event {} missing numeric ref", ev.seq.get())))?;
                let target_idx = by_seq.get(&target_ref).copied().ok_or_else(|| CoreError::InvalidState(format!("event {} unknown ref {target_ref}", ev.seq.get())))?;
                by_seq.insert(ev.seq.get(), target_idx);
                let att = attempts.get_mut(target_idx).ok_or_else(|| CoreError::InvalidState("attempt index out of bounds".into()))?;
                match other {
                    "claim" => att.worker = Some(ev.actor.clone()),
                    "release" => att.worker = None,
                    "submit" | "recover" => { apply_usage_patch(att, d); att.submission = Some(ev.seq); att.state = AttemptState::Pending; }
                    "review" | "correct" => {
                        let verdict = d.opt_str("verdict").and_then(Verdict::parse_str)
                            .ok_or_else(|| CoreError::InvalidState(format!("review {} invalid verdict", ev.seq.get())))?;
                        att.verdict = Some(verdict);
                        att.review = Some(ev.seq);
                        att.state = AttemptState::Reviewed;
                        att.reviewer = Some(ev.actor.clone());
                        att.reviewed_epoch = parse_rfc3339_epoch_secs(&ev.received_iso);
                        if d.get("critical").is_some_and(|v| !v.is_null()) { att.critical = d.bool("critical"); }
                        if d.get("reopened").is_some_and(|v| !v.is_null()) { att.reopened = d.bool("reopened"); }
                    }
                    _ => {}
                }
            }
        }
    }

    let mut seen: BTreeSet<(Cohort, String)> = BTreeSet::new();
    for att in &mut attempts {
        if matches!(att.cohort, Cohort::Matched | Cohort::Historical | Cohort::Eligible) {
            att.stage = Stage::Comparison;
        } else if att.verdict == Some(Verdict::Environment) {
            att.stage = Stage::Environment;
        } else {
            let key = (att.cohort, att.task.clone());
            att.stage = if seen.contains(&key) { Stage::Retry } else { Stage::Start };
            if att.verdict.is_some() { seen.insert(key); }
        }
    }
    Ok(attempts)
}

fn apply_usage_patch(att: &mut Attempt, d: &Map<String, Value>) {
    if let Some(t) = d.u64("tokens") { att.tokens = Some(Tokens::new(t)); }
    if let Some(f) = d.u64("fresh") { att.fresh = Some(Tokens::new(f)); }
    if let Some(dur) = duration_field(d, "seconds") { att.duration = Some(dur); }
    match (d.opt_str("model"), d.opt_str("effort")) {
        (Some(m), e) => (att.model, att.effort) = normalize_setting(m, e.unwrap_or(&att.effort)),
        (None, Some(e)) => (att.model, att.effort) = normalize_setting(&att.model, e),
        (None, None) => {}
    }
}

fn u8_field(d: &Map<String, Value>, key: &str) -> Option<u8> { d.u64(key).and_then(|v| u8::try_from(v).ok()) }

fn duration_field(d: &Map<String, Value>, key: &str) -> Option<MilliSeconds> {
    let v = d.get(key)?;
    if let Some(u) = v.as_u64() { MilliSeconds::from_secs(u).ok() }
    else if let Some(s) = v.as_str() { MilliSeconds::from_seconds_str(s).ok() }
    else if v.is_number() { MilliSeconds::from_seconds_str(&v.to_string()).ok() }
    else { None }
}
