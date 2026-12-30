//! Typed zero-I/O projections per capability tier. Never serialize a raw `Task` to Tier 1.

use super::codec::MAX_COUNT;
use super::manifest::Capability;
use crate::util::hash::encode_lower_hex;
use crate::util::redact::redact_text;
use anyhow::{anyhow, ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

const LIFECYCLE_STATES: &[&str] = &["queued", "starting", "running", "review", "failed", "done"];
const FORBIDDEN_TIER1_KEYS: &[&str] = &[
    "title",
    "prompt",
    "worktree",
    "branch",
    "command",
    "path",
    "account",
    "email",
    "line",
    "session",
    "pid",
    "program",
    "doing",
    "stderr",
    "stdout",
    "token",
    "secret",
    "password",
    "api_key",
    "credential",
];
const USAGE_METRICS: &[&str] = &[
    "input",
    "cache_read",
    "cache_write",
    "output",
    "reasoning",
    "reasoning_ms",
    "elapsed_ms",
    "tool_wait_ms",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Op {
    Upsert,
    Delete,
}

/// Deterministic salt-scoped opaque ID mapper returning 32-char lowercase hex SHA-256 prefixes.
pub(crate) struct ScopeMapper {
    salt: [u8; 16],
}

impl ScopeMapper {
    #[must_use]
    pub(crate) fn new(salt: [u8; 16]) -> Self {
        Self { salt }
    }

    #[must_use]
    pub(crate) fn scope_id(&self, kind: &str, raw: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.salt);
        hasher.update([0u8]);
        hasher.update(kind.as_bytes());
        hasher.update([0u8]);
        hasher.update(raw.as_bytes());
        let digest = hasher.finalize();
        encode_lower_hex(&digest[..16])
    }
}

#[must_use]
const fn valid_lifecycle_bounds(revision: u64, elapsed_ms: u64) -> bool {
    revision >= 1 && revision <= MAX_COUNT && elapsed_ms <= MAX_COUNT
}

fn is_forbidden_tier1_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    FORBIDDEN_TIER1_KEYS.iter().any(|k| *k == lower)
}

fn value_is_tier1_safe(val: &Value) -> bool {
    match val {
        Value::Object(map) => map
            .iter()
            .all(|(k, v)| !is_forbidden_tier1_key(k) && value_is_tier1_safe(v)),
        Value::Array(items) => items.iter().all(value_is_tier1_safe),
        _ => true,
    }
}

/// Returns `true` only if `cap` is Tier 1 and `val` is a JSON object free of forbidden Tier-2 keys.
#[must_use]
pub(crate) fn is_tier1_safe_record(cap: Capability, val: &Value) -> bool {
    cap.tier() == 1 && val.is_object() && value_is_tier1_safe(val)
}

/// Projects a single Tier-1 `telemetry.lifecycle` record.
pub(crate) fn project_lifecycle(
    mapper: &ScopeMapper,
    task_num: u32,
    state: &str,
    elapsed_ms: u64,
    revision: u64,
) -> Result<Value> {
    ensure!(LIFECYCLE_STATES.contains(&state), "Unsupported task state");
    ensure!(
        valid_lifecycle_bounds(revision, elapsed_ms),
        "Lifecycle revision or elapsed_ms out of bounds"
    );
    let raw_id = task_num.to_string();
    let out = json!({
        "task_id": mapper.scope_id("task", &raw_id),
        "event_id": mapper.scope_id("lifecycle", &format!("{raw_id}:{revision}:{state}")),
        "revision": revision,
        "state": state,
        "elapsed_ms": elapsed_ms,
    });
    ensure!(is_tier1_safe_record(Capability::TelemetryLifecycle, &out), "Tier-1 safety check failed");
    Ok(out)
}

fn req_str<'a>(obj: &'a Value, key: &str) -> Result<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("Missing field {key}"))
}

fn opt_str_or_null(obj: &Value, key: &str) -> Value {
    match obj.get(key).and_then(Value::as_str) {
        Some(s) => Value::String(s.to_owned()),
        None => Value::Null,
    }
}

fn opt_scoped_or_null(mapper: &ScopeMapper, kind: &str, obj: &Value, key: &str) -> Value {
    match obj.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
        Some(s) => Value::String(mapper.scope_id(kind, s)),
        None => Value::Null,
    }
}

fn bounded_u64(obj: &Value, key: &str) -> Result<u64> {
    let n = obj
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("Missing integer field {key}"))?;
    ensure!(n <= MAX_COUNT, "Counter out of bounds");
    Ok(n)
}

fn project_metric(v: Option<&Value>, default_unit: &str) -> Value {
    let Some(obj) = v.and_then(Value::as_object) else {
        return json!({
            "value": Value::Null,
            "unit": default_unit,
            "method": "unknown",
            "missing_reason": "missing"
        });
    };
    let val = obj
        .get("value")
        .and_then(Value::as_u64)
        .filter(|&n| n <= MAX_COUNT)
        .map_or(Value::Null, Value::from);
    let unit = obj
        .get("unit")
        .and_then(Value::as_str)
        .unwrap_or(default_unit);
    let method = obj
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let missing_reason = match obj.get("missing_reason").and_then(Value::as_str) {
        Some(s) => Value::String(s.to_owned()),
        None => Value::Null,
    };
    json!({
        "value": val,
        "unit": unit,
        "method": method,
        "missing_reason": missing_reason
    })
}

/// Routes a `src/measurement` record (nested under `body` or flattened) into a sanitized
/// Tier-1 capability payload. Projects `host.coverage`, `host.gap`, and `host.version` into
/// `telemetry.usage` with `kind: "coverage"|"gap"|"version"`, and returns `Ok(None)` for
/// private host-only records (`host.turn`, `host.run`, etc.).
pub(crate) fn project_measurement_record(
    mapper: &ScopeMapper,
    raw: &Value,
) -> Result<Option<(Capability, Value)>> {
    let (topic, payload) = match raw.get("body").and_then(Value::as_object) {
        Some(body) => (
            body.get("topic")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("Missing measurement topic"))?,
            body.get("record")
                .ok_or_else(|| anyhow!("Missing measurement record body"))?,
        ),
        None => (
            req_str(raw, "topic")?,
            raw.get("record")
                .ok_or_else(|| anyhow!("Missing measurement record body"))?,
        ),
    };

    if topic.starts_with("host.")
        && !matches!(topic, "host.coverage" | "host.gap" | "host.version")
    {
        return Ok(None);
    }

    let cap = match topic {
        "task.lifecycle" | "telemetry.lifecycle" => Capability::TelemetryLifecycle,
        "task.shape" | "telemetry.shape" => Capability::TelemetryShape,
        "run.model" | "telemetry.model" => Capability::TelemetryModel,
        "turn.usage" | "telemetry.usage" | "host.coverage" | "host.gap" | "host.version" => {
            Capability::TelemetryUsage
        }
        "task.outcome" | "telemetry.outcome" => Capability::TelemetryOutcome,
        _ => return Err(anyhow!("Unsupported measurement topic")),
    };

    let task_id = mapper.scope_id("task", req_str(raw, "task_id")?);
    let event_id = mapper.scope_id("event", req_str(raw, "event_id")?);
    let revision = bounded_u64(raw, "revision")?;
    ensure!(revision >= 1, "Measurement revision must be >= 1");

    let mut rec = Map::new();
    match topic {
        "host.coverage" => {
            rec.insert("kind".into(), Value::String("coverage".into()));
            let elig = payload
                .get("eligible_starts")
                .and_then(Value::as_u64)
                .filter(|&n| n <= MAX_COUNT)
                .map_or(Value::Null, Value::from);
            rec.insert("eligible_starts".into(), elig);
            for key in [
                "observed_starts",
                "repeated_readings",
                "unrecognized_labels",
                "pauses",
            ] {
                let n = payload
                    .get(key)
                    .and_then(Value::as_u64)
                    .filter(|&v| v <= MAX_COUNT)
                    .unwrap_or(0);
                rec.insert(key.into(), Value::from(n));
            }
            let mut dropped_map = Map::new();
            if let Some(d) = payload.get("dropped").and_then(Value::as_object) {
                for (k, v) in d {
                    if !is_forbidden_tier1_key(k) {
                        if let Some(n) = v.as_u64().filter(|&n| n <= MAX_COUNT) {
                            dropped_map.insert(k.clone(), Value::from(n));
                        }
                    }
                }
            }
            rec.insert("dropped".into(), Value::Object(dropped_map));
            rec.insert(
                "has_ended".into(),
                Value::Bool(payload.get("has_ended").and_then(Value::as_bool).unwrap_or(false)),
            );
        }
        "host.gap" => {
            rec.insert("kind".into(), Value::String("gap".into()));
            rec.insert("reason".into(), opt_str_or_null(payload, "reason"));
        }
        "host.version" => {
            rec.insert("kind".into(), Value::String("version".into()));
            rec.insert("provider".into(), opt_str_or_null(payload, "provider"));
            let ver = payload
                .get("version")
                .and_then(Value::as_array)
                .filter(|arr| arr.len() == 3 && arr.iter().all(|x| x.as_u64().is_some()))
                .cloned()
                .map_or(Value::Null, Value::Array);
            rec.insert("version".into(), ver);
            rec.insert(
                "is_reviewed".into(),
                Value::Bool(
                    payload
                        .get("is_reviewed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                ),
            );
        }
        _ => match cap {
            Capability::TelemetryLifecycle => {
                let state = req_str(payload, "state")?;
                ensure!(LIFECYCLE_STATES.contains(&state), "Unsupported task state");
                let elapsed_ms = bounded_u64(payload, "elapsed_ms")?;
                rec.insert("state".into(), Value::String(state.to_owned()));
                rec.insert("elapsed_ms".into(), Value::from(elapsed_ms));
            }
            Capability::TelemetryShape => {
                rec.insert("family".into(), opt_str_or_null(payload, "family"));
                rec.insert("operation".into(), opt_str_or_null(payload, "operation"));
                for score_key in ["complexity", "difficulty"] {
                    let score = payload
                        .get(score_key)
                        .and_then(Value::as_u64)
                        .filter(|n| (1..=5).contains(n))
                        .map_or(Value::Null, Value::from);
                    rec.insert(score_key.into(), score);
                }
                rec.insert("ambiguity".into(), opt_str_or_null(payload, "ambiguity"));
                rec.insert(
                    "classifier_version".into(),
                    opt_str_or_null(payload, "classifier_version"),
                );
                rec.insert("role".into(), opt_str_or_null(payload, "role"));
                rec.insert(
                    "parent_id".into(),
                    opt_scoped_or_null(mapper, "task", payload, "parent_id"),
                );
            }
            Capability::TelemetryModel => {
                rec.insert(
                    "run_id".into(),
                    opt_scoped_or_null(mapper, "run", payload, "run_id"),
                );
                rec.insert("provider".into(), opt_str_or_null(payload, "provider"));
                rec.insert(
                    "requested_model".into(),
                    opt_str_or_null(payload, "requested_model"),
                );
                rec.insert(
                    "served_model".into(),
                    opt_str_or_null(payload, "served_model"),
                );
                rec.insert(
                    "requested_effort".into(),
                    opt_str_or_null(payload, "requested_effort"),
                );
                rec.insert(
                    "served_effort".into(),
                    opt_str_or_null(payload, "served_effort"),
                );
                rec.insert(
                    "permission_class".into(),
                    opt_str_or_null(payload, "permission_class"),
                );
            }
            Capability::TelemetryUsage => {
                rec.insert(
                    "run_id".into(),
                    opt_scoped_or_null(mapper, "run", payload, "run_id"),
                );
                rec.insert(
                    "prompt_id".into(),
                    opt_scoped_or_null(mapper, "prompt", payload, "prompt_id"),
                );
                rec.insert(
                    "turn_id".into(),
                    opt_scoped_or_null(mapper, "turn", payload, "turn_id"),
                );
                rec.insert(
                    "call_id".into(),
                    opt_scoped_or_null(mapper, "call", payload, "call_id"),
                );
                for metric in USAGE_METRICS {
                    let default_unit = if metric.ends_with("_ms") { "ms" } else { "tokens" };
                    rec.insert(
                        (*metric).into(),
                        project_metric(payload.get(*metric), default_unit),
                    );
                }
            }
            Capability::TelemetryOutcome => {
                rec.insert("verdict".into(), opt_str_or_null(payload, "verdict"));
                for key in ["check_pass_count", "check_fail_count", "correction_count"] {
                    let n = payload
                        .get(key)
                        .and_then(Value::as_u64)
                        .filter(|&v| v <= MAX_COUNT)
                        .unwrap_or(0);
                    rec.insert(key.into(), Value::from(n));
                }
                rec.insert(
                    "interruption_class".into(),
                    opt_str_or_null(payload, "interruption_class"),
                );
                rec.insert(
                    "evidence_kind".into(),
                    opt_str_or_null(payload, "evidence_kind"),
                );
            }
            _ => return Err(anyhow!("Unexpected non-Tier-1 capability")),
        },
    }

    let mut out = Map::new();
    out.insert("task_id".into(), Value::String(task_id));
    out.insert("event_id".into(), Value::String(event_id));
    out.insert("revision".into(), Value::from(revision));
    if let Some(root) = raw.get("root_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        out.insert("root_id".into(), Value::String(mapper.scope_id("root", root)));
    }
    if let Some(worker) = raw.get("worker_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        out.insert(
            "worker_id".into(),
            Value::String(mapper.scope_id("worker", worker)),
        );
    }
    if let Some(source) = raw.get("source").and_then(Value::as_str) {
        out.insert("source".into(), Value::String(source.to_owned()));
    }
    if let Some(scope) = raw.get("scope").and_then(Value::as_str) {
        out.insert("scope".into(), Value::String(scope.to_owned()));
    }
    if let Some(calls) = raw.get("calls").and_then(Value::as_u64).filter(|&n| n <= MAX_COUNT) {
        out.insert("calls".into(), Value::from(calls));
    }
    out.insert("record".into(), Value::Object(rec));

    let value = Value::Object(out);
    ensure!(is_tier1_safe_record(cap, &value), "Tier-1 safety check failed");
    Ok(Some((cap, value)))
}

/// Optional live context/wait enrichments for `board.tasks`.
#[derive(Clone, Debug, Default)]
pub(crate) struct TaskEnrichment<'a> {
    pub(crate) board_id: Option<&'a str>,
    pub(crate) cwd_label: Option<&'a str>,
    pub(crate) wait_why: Option<&'a str>,
    pub(crate) wait_tool: Option<&'a str>,
    pub(crate) context_tokens: Option<u64>,
    pub(crate) context_limit: Option<u64>,
    pub(crate) context_percent: Option<u8>,
}

/// Projects a Tier-2 `board.tasks` `TaskView` without raw prompts, accounts, or IPC tokens.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub(crate) fn project_task_view(task: &crate::board::Task, worktree: &str, branch: &str) -> Value {
    project_task_view_enriched(task, worktree, branch, &TaskEnrichment::default())
}

/// Projects an enriched Tier-2 `board.tasks` `TaskView` with runtime group, wait, and context metadata.
#[must_use]
pub(crate) fn project_task_view_enriched(
    task: &crate::board::Task,
    worktree: &str,
    branch: &str,
    extra: &TaskEnrichment<'_>,
) -> Value {
    let mut obj = json!({
        "id": task.id,
        "title": task.title,
        "state": task.state,
        "attempt": task.attempt,
        "parent": task.parent,
        "needs": task.needs,
        "provider": task.provider,
        "model": task.model,
        "effort": task.effort,
        "place": task.place,
        "attention": task.attention,
        "line": task.line,
        "worktree": worktree,
        "branch": branch,
        "flag": task.flag,
        "created": task.created,
        "began": task.began,
        "updated": task.updated,
        "turned": task.turned,
        "grade": task.grade,
        "has_checks": task.has_checks,
        "checks": task.checks,
        "goal_mode": task.goal_mode,
        "swarm_mode": task.swarm_mode,
        "swarm": task.swarm,
        "group": task.group,
        "running_via": task.running_via,
        "said": task.said.as_deref().map(redact_text),
        "pid": task.pid,
        "held": task.held,
        "open_todos": task.open_todos,
        "unread": task.unread,
        "ready": task.ready,
        "session": task.session,
        "cwd_label": extra.cwd_label,
        "wait_why": extra.wait_why,
        "wait_tool": extra.wait_tool,
        "context_tokens": extra.context_tokens,
        "context_limit": extra.context_limit,
        "context_percent": extra.context_percent,
    });
    if let (Some(bid), Some(map)) = (extra.board_id, obj.as_object_mut()) {
        map.insert("board_id".into(), Value::String(bid.to_owned()));
    }
    obj
}

/// Projects a Tier-2 `board.processes` event with secret redaction on command and doing text.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub(crate) fn project_proc_event(
    task_id: u32,
    attempt: u32,
    watched: bool,
    shared: bool,
    proc: &crate::procs::Proc,
) -> Value {
    project_proc_event_for_board(None, task_id, attempt, watched, shared, proc)
}

#[must_use]
pub(crate) fn project_proc_event_for_board(
    board_id: Option<&str>,
    task_id: u32,
    attempt: u32,
    watched: bool,
    shared: bool,
    proc: &crate::procs::Proc,
) -> Value {
    let mut obj = json!({
        "task_id": task_id,
        "attempt": attempt,
        "watched": watched,
        "shared": shared,
        "id": proc.id,
        "parent": proc.parent,
        "pid": proc.pid,
        "program": proc.program,
        "kind": proc.kind,
        "doing": redact_text(&proc.doing),
        "command": redact_text(&proc.command),
        "state": proc.state,
        "started": proc.started,
        "ended": proc.ended,
        "exit": proc.exit,
    });
    if let (Some(bid), Some(map)) = (board_id, obj.as_object_mut()) {
        map.insert("board_id".into(), Value::String(bid.to_owned()));
    }
    obj
}

/// Projects a Tier-2 `board.activity` `"agent"` variant.
#[must_use]
pub(crate) fn project_activity_agent(board_id: &str, task_id: u32, agent: &Value) -> Value {
    let field = |k: &str| agent.get(k).cloned().unwrap_or(Value::Null);
    json!({
        "type": "agent",
        "board_id": board_id,
        "task_id": task_id,
        "id": field("id"),
        "parent": field("parent"),
        "provider": field("provider"),
        "role": field("role"),
        "title": field("title"),
        "model": field("model"),
        "effort": field("effort"),
        "state": field("state"),
        "doing": field("doing"),
        "steps": field("steps"),
        "started": field("started"),
        "updated": field("updated"),
        "ended": field("ended"),
        "cli": field("cli"),
        "depth": field("depth"),
        "swarm_phase": field("swarm_phase"),
        "swarm_role": field("swarm_role"),
        "swarm_task": field("swarm_task"),
        "wake_mode": field("wake_mode"),
    })
}

/// Projects a Tier-2 `board.activity` `"call"` variant.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub(crate) fn project_activity_call(
    board_id: &str,
    task_id: u32,
    agent_id: Option<&str>,
    call_id: &str,
    tool: &str,
    class: &str,
    mcp_server: Option<&str>,
    mcp_tool: Option<&str>,
    state: &str,
    ok: bool,
    error: Option<&str>,
    duration_ms: Option<u64>,
    by_subagent: bool,
    turn: Option<u64>,
    at: u64,
) -> Value {
    json!({
        "type": "call",
        "board_id": board_id,
        "task_id": task_id,
        "agent_id": agent_id,
        "call_id": call_id,
        "tool": tool,
        "class": class,
        "mcp_server": mcp_server,
        "mcp_tool": mcp_tool,
        "state": state,
        "ok": ok,
        "error": error.map(redact_text),
        "duration_ms": duration_ms,
        "by_subagent": by_subagent,
        "turn": turn,
        "at": at,
    })
}

/// Projects a Tier-2 `board.activity` `"resource"` variant.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub(crate) fn project_activity_resource(
    board_id: &str,
    task_id: u32,
    agent_id: Option<&str>,
    call_id: Option<&str>,
    kind: &str,
    op: &str,
    path: Option<&str>,
    url: Option<&str>,
    outside: bool,
    server: Option<&str>,
    at: u64,
) -> Value {
    json!({
        "type": "resource",
        "board_id": board_id,
        "task_id": task_id,
        "agent_id": agent_id,
        "call_id": call_id,
        "kind": kind,
        "op": op,
        "path": path,
        "url": url,
        "outside": outside,
        "server": server,
        "at": at,
    })
}

/// Projects a Tier-2 `board.activity` `"clash"` variant.
#[must_use]
pub(crate) fn project_activity_clash(
    board_id: &str,
    task_id: u32,
    other_task_id: Option<u32>,
    path: &str,
    kind: &str,
    at: u64,
) -> Value {
    json!({
        "type": "clash",
        "board_id": board_id,
        "task_id": task_id,
        "other_task_id": other_task_id,
        "path": path,
        "kind": kind,
        "at": at,
    })
}

/// Projects a Tier-2 `board.activity` `"context"` variant.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub(crate) fn project_activity_context(
    board_id: &str,
    task_id: u32,
    agent_id: &str,
    summary: &crate::activity::ContextSummary,
    handoff_suggested: bool,
    wait_why: Option<&str>,
    wait_tool: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Value {
    json!({
        "type": "context",
        "board_id": board_id,
        "task_id": task_id,
        "agent_id": agent_id,
        "used_tokens": summary.used_tokens,
        "limit_tokens": summary.limit_tokens,
        "percent": summary.percent,
        "cue": summary.cue,
        "handoff_suggested": handoff_suggested,
        "wait_why": wait_why,
        "wait_tool": wait_tool,
        "model": model,
        "effort": effort,
    })
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn lifecycle_revision_bounded() {
        let revision: u64 = kani::any();
        let elapsed_ms: u64 = kani::any();
        let ok = valid_lifecycle_bounds(revision, elapsed_ms);
        if ok {
            assert!(revision >= 1 && revision <= MAX_COUNT);
            assert!(elapsed_ms <= MAX_COUNT);
        } else {
            assert!(revision == 0 || revision > MAX_COUNT || elapsed_ms > MAX_COUNT);
        }
        assert!(is_forbidden_tier1_key("title"));
        assert!(is_forbidden_tier1_key("prompt"));
        assert!(is_forbidden_tier1_key("worktree"));
        assert!(is_forbidden_tier1_key("branch"));
        assert!(is_forbidden_tier1_key("command"));
        assert!(is_forbidden_tier1_key("path"));
        assert!(is_forbidden_tier1_key("account"));
        assert!(is_forbidden_tier1_key("email"));
        assert!(is_forbidden_tier1_key("line"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_mapper_is_deterministic_per_salt_and_kind() {
        let m1 = ScopeMapper::new([1u8; 16]);
        let m2 = ScopeMapper::new([2u8; 16]);
        let a = m1.scope_id("task", "42");
        assert_eq!(a.len(), 32);
        assert_eq!(a, m1.scope_id("task", "42"));
        assert_ne!(a, m1.scope_id("run", "42"));
        assert_ne!(a, m2.scope_id("task", "42"));
    }

    #[test]
    fn measurement_projection_strips_tier2_and_skips_host() -> Result<()> {
        let mapper = ScopeMapper::new([9u8; 16]);
        let host_rec = json!({
            "task_id": "t1", "event_id": "e1", "revision": 1,
            "body": { "topic": "host.turn", "record": { "prompt": "secret" } }
        });
        assert!(project_measurement_record(&mapper, &host_rec)?.is_none());

        // host.coverage, host.gap, host.version are projected safely into TelemetryUsage!
        let cov_rec = json!({
            "task_id": "t1", "event_id": "e_cov", "revision": 1,
            "body": {
                "topic": "host.coverage",
                "record": {
                    "eligible_starts": 5,
                    "observed_starts": 4,
                    "repeated_readings": 1,
                    "unrecognized_labels": 0,
                    "dropped": { "quarantined": 1 },
                    "pauses": 0,
                    "has_ended": true
                }
            }
        });
        let (cov_cap, cov_val) = project_measurement_record(&mapper, &cov_rec)?
            .ok_or_else(|| anyhow!("expected host.coverage projection"))?;
        assert_eq!(cov_cap, Capability::TelemetryUsage);
        assert_eq!(cov_val["record"]["kind"], "coverage");
        assert_eq!(cov_val["record"]["observed_starts"], 4);
        assert!(is_tier1_safe_record(cov_cap, &cov_val));

        let gap_rec = json!({
            "task_id": "t1", "event_id": "e_gap", "revision": 1,
            "body": { "topic": "host.gap", "record": { "reason": "reset" } }
        });
        let (gap_cap, gap_val) = project_measurement_record(&mapper, &gap_rec)?
            .ok_or_else(|| anyhow!("expected host.gap projection"))?;
        assert_eq!(gap_cap, Capability::TelemetryUsage);
        assert_eq!(gap_val["record"]["kind"], "gap");
        assert_eq!(gap_val["record"]["reason"], "reset");

        let ver_rec = json!({
            "task_id": "t1", "event_id": "e_ver", "revision": 1,
            "body": { "topic": "host.version", "record": { "provider": "codex", "version": [0, 150, 0], "is_reviewed": true } }
        });
        let (ver_cap, ver_val) = project_measurement_record(&mapper, &ver_rec)?
            .ok_or_else(|| anyhow!("expected host.version projection"))?;
        assert_eq!(ver_cap, Capability::TelemetryUsage);
        assert_eq!(ver_val["record"]["kind"], "version");
        assert_eq!(ver_val["record"]["provider"], "codex");

        let raw = json!({
            "task_id": "raw-task",
            "event_id": "raw-ev",
            "revision": 2,
            "root_id": "raw-root",
            "worker_id": "raw-worker",
            "source": "codex:1",
            "body": {
                "topic": "task.shape",
                "record": {
                    "family": "code",
                    "operation": "edit",
                    "complexity": 3,
                    "difficulty": 4,
                    "role": "standalone",
                    "parent_id": "raw-parent",
                    "prompt": "MUST BE STRIPPED",
                    "title": "MUST BE STRIPPED"
                }
            }
        });
        let (cap, projected) = project_measurement_record(&mapper, &raw)?
            .ok_or_else(|| anyhow!("expected projected record"))?;
        assert_eq!(cap, Capability::TelemetryShape);
        assert!(is_tier1_safe_record(cap, &projected));
        assert_ne!(projected["task_id"], "raw-task");
        assert!(projected["record"].get("prompt").is_none());
        assert!(projected["record"].get("title").is_none());
        assert!(!is_tier1_safe_record(Capability::BoardTasks, &projected));
        assert!(!is_tier1_safe_record(
            Capability::TelemetryLifecycle,
            &json!({"task_id": "x", "title": "leak"})
        ));
        Ok(())
    }

    #[test]
    fn lifecycle_and_tier2_projections() -> Result<()> {
        let mapper = ScopeMapper::new([7u8; 16]);
        let lc = project_lifecycle(&mapper, 12, "running", 450, 1)?;
        assert_eq!(lc["state"], "running");
        assert_eq!(lc["elapsed_ms"], 450);
        assert!(project_lifecycle(&mapper, 12, "cancelled", 0, 1).is_err());
        assert!(project_lifecycle(&mapper, 12, "done", 0, 0).is_err());

        #[allow(clippy::field_reassign_with_default)]
        let mut task = crate::board::Task::default();
        task.id = 12;
        task.title = "Build router".into();
        task.state = "running".into();
        task.prompt = "NEVER EXPOSE".into();
        task.account = "user-acct".into();
        let tv = project_task_view(&task, ".entomatica/worktrees/12", "entomatica/12");
        assert_eq!(tv["id"], 12);
        assert_eq!(tv["worktree"], ".entomatica/worktrees/12");
        assert!(tv.get("prompt").is_none());
        assert!(tv.get("account").is_none());

        let fake_tok = format!("{}-{}", "sk", "1234567890abcdef1234");
        let proc = crate::procs::Proc {
            id: "1-2".into(),
            parent: None,
            pid: 100,
            program: "curl".into(),
            kind: "other",
            doing: "Calls api".into(),
            command: format!("curl -H 'Authorization: Bearer {fake_tok}' https://example.test"),
            state: "running",
            started: 1000,
            ended: None,
            exit: None,
            shared: false,
        };
        let pe = project_proc_event(12, 1, true, false, &proc);
        assert!(!pe["command"].as_str().unwrap_or("").contains(&fake_tok));

        let ctx = crate::activity::ContextSummary {
            used_tokens: 1000,
            limit_tokens: Some(4000),
            percent: Some(25),
            cue: "normal".into(),
        };
        let ce = project_activity_context(
            "b1",
            12,
            "a1",
            &ctx,
            false,
            Some("permission"),
            Some("Bash"),
            Some("claude-sonnet"),
            Some("high"),
        );
        assert_eq!(ce["type"], "context");
        assert_eq!(ce["board_id"], "b1");
        assert_eq!(ce["percent"], 25);
        assert_eq!(ce["wait_why"], "permission");

        let call = project_activity_call(
            "b1", 12, Some("sub-1"), "c1", "Edit", "edit", None, None, "end", true, None, Some(42), true, Some(2), 1000,
        );
        assert_eq!(call["type"], "call");
        assert_eq!(call["tool"], "Edit");

        let res = project_activity_resource(
            "b1", 12, None, Some("c1"), "file", "write", Some("src/main.rs"), None, false, None, 1000,
        );
        assert_eq!(res["type"], "resource");
        assert_eq!(res["path"], "src/main.rs");

        let clash = project_activity_clash("b1", 12, Some(15), "src/lib.rs", "git", 1000);
        assert_eq!(clash["type"], "clash");
        assert_eq!(clash["other_task_id"], 15);
        Ok(())
    }
}
