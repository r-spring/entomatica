//! Native in-process integration with LongHoriZen (`longhorizen-embed`).
//!
//! Captures anonymized task outcome receipts on finish, discard, merge, and done when a task has
//! attached `horizon_meta` or board preference `horizon.auto` is enabled. Never spawns Python,
//! never calls any model/provider automatically, and warns without blocking on capture errors.

use crate::board::Board;
use crate::horizon_algo::{
    self, ActiveTaskMetrics, BucketSpec, CandidateEvidence, ControlDirective, ControlSignal,
    HorizonClass, ProviderHeadroom, RouteDecision, TelemetryEpisode,
};
use crate::{history, home, session, usage};
use anyhow::{bail, ensure, Context, Result};
use longhorizen_embed::{
    AdvisorySnapshot, EmitSummary, HorizonAttachment, HumanReviewInput, LocalCheckKind,
    SelectionOverride, TaskOutcomeInput,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

/// Board preference enabling automatic outcome capture for tasks without explicit attachment.
pub const PREF_AUTO: &str = "horizon.auto";
/// Format-4 `facts` key holding validated `HorizonAttachment` metadata for a task.
pub const FACT_META: &str = "horizon_meta";
/// Format-4 `facts` key holding the pre-execution shadow-mode algorithm prediction for a task.
pub const FACT_PREDICTION: &str = "horizon_prediction";
/// Legacy board preference consulted as read fallback for pre-upgrade tasks.
pub const LEGACY_PREF_META: &str = "ui.horizon";
/// Schema version for append-only passive telemetry episodes.
const TELEMETRY_SCHEMA_VERSION: u32 = 1;

/// Max age in seconds matching `longhorizen_store::catalog_io::CATALOG_MAX_AGE_SECS`.
const CATALOG_MAX_AGE_SECS: i64 = 86_400;
const MAX_EVIDENCE_CHARS: usize = 400;
const MAX_QUOTA_DELTA_BPS: i32 = 100_000;

/// Resolves the LongHoriZen state directory (`ENTOMATICA_HORIZON_DIR`, or `<HOME>/.longhorizen`).
pub fn horizon_dir() -> PathBuf {
    if let Some(raw) = std::env::var_os("ENTOMATICA_HORIZON_DIR") {
        if !raw.is_empty() {
            return PathBuf::from(raw);
        }
    }
    home_dir().join(".longhorizen")
}

fn home_dir() -> PathBuf {
    if let Some(h) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(h);
    }
    if let Some(h) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(h);
    }
    home::user().unwrap_or_else(|_| PathBuf::from("."))
}

/// Returns whether automatic outcome capture is enabled on this board.
pub fn auto_enabled(db: &Board) -> bool {
    match db.pref(PREF_AUTO).ok().flatten() {
        Some(raw) => {
            let trimmed = raw.trim();
            trimmed == "1"
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("on")
        }
        None => false,
    }
}

/// Enables or disables automatic outcome capture on this board (`horizon.auto`).
pub fn set_auto(db: &Board, on: bool) -> Result<()> {
    db.set_pref(PREF_AUTO, if on { "1" } else { "0" })
}

/// Reads validated attachment metadata for task `id` from `facts["horizon_meta"]`,
/// falling back to the legacy `ui.horizon` board preference for pre-upgrade tasks.
pub fn task_meta(db: &Board, id: u32) -> Option<Value> {
    if let Ok(Some(raw)) = db.fact(id, FACT_META) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if val.is_object() {
                return Some(val);
            }
        }
    }
    let legacy_raw = db.pref(LEGACY_PREF_META).ok().flatten()?;
    let legacy: Value = serde_json::from_str(&legacy_raw).ok()?;
    let key = id.to_string();
    if let Some(entry) = legacy.get(&key) {
        if entry.is_object() {
            return Some(entry.clone());
        }
    }
    if let Some(entry) = legacy.get("tasks").and_then(|t| t.get(&key)) {
        if entry.is_object() {
            return Some(entry.clone());
        }
    }
    if legacy.get("task_id").and_then(Value::as_u64) == Some(u64::from(id)) {
        return Some(legacy);
    }
    None
}

/// Stores attachment metadata for task `id` in format-4 `facts["horizon_meta"]`.
pub fn set_task_meta(db: &Board, id: u32, val: &Value) -> Result<()> {
    let encoded = serde_json::to_string(val).context("Could not serialize horizon metadata")?;
    db.set_fact(id, FACT_META, &encoded)
}

/// Validates mutually exclusive `--pass` and `--miss` flags.
pub fn parse_verdict_flags(pass: bool, miss: bool) -> Result<Option<&'static str>> {
    ensure!(!(pass && miss), "Use either --pass or --miss, not both");
    if pass {
        Ok(Some("pass"))
    } else if miss {
        Ok(Some("fail"))
    } else {
        Ok(None)
    }
}

/// Modified time and length of `<horizon_dir>/catalog-v1.json` and this board's telemetry file
/// for feed change detection.
pub fn catalog_stamp() -> Option<(SystemTime, u64)> {
    let path = horizon_dir().join("catalog-v1.json");
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Combined change stamp across `catalog-v1.json` and this board's passive telemetry JSONL.
pub fn feed_stamp(db: &Board) -> (Option<(SystemTime, u64)>, Option<(SystemTime, u64)>) {
    let cat = catalog_stamp();
    let tel = fs::metadata(telemetry_path(&horizon_dir(), &db.project))
        .ok()
        .and_then(|m| Some((m.modified().ok()?, m.len())));
    (cat, tel)
}

/// Compact badge text for the TUI header (`LH:ON` / `LH:OFF`), or `None` when inactive.
pub fn badge_text(db: &Board) -> Option<&'static str> {
    if auto_enabled(db) {
        Some("LH:ON")
    } else if horizon_dir().join("catalog-v1.json").is_file() {
        Some("LH:OFF")
    } else {
        None
    }
}

/// Status payload emitted by `horizon status --json` and the `follow` feed.
pub fn status_value(db: &Board) -> Value {
    let dir = horizon_dir();
    let auto_pref = db.pref(PREF_AUTO).ok().flatten();
    let auto = auto_enabled(db);
    let auto_explicit = auto_pref.is_some();
    let st = longhorizen_embed::status(&dir).ok();
    let (pending, catalog_fresh) = read_catalog_meta(&dir);
    let telemetry_this_board = count_jsonl_lines(&telemetry_path(&dir, &db.project));
    let telemetry_episodes = count_all_telemetry_lines(&dir);
    let active_alerts = if auto {
        evaluate_board_controls(db)
            .iter()
            .filter(|d| d.signal != ControlSignal::Nominal)
            .count()
    } else {
        0
    };
    let enabled = auto || st.as_ref().is_some_and(|s| s.enabled);
    json!({
        "enabled": enabled,
        "auto": auto,
        "auto_explicit": auto_explicit,
        "algo_policy": horizon_algo::ALGO_POLICY,
        "through": st.as_ref().and_then(|s| s.through),
        "buckets_with_advice": st.as_ref().map_or(0, |s| s.buckets_with_advice),
        "pending": pending,
        "pending_live": st.as_ref().map_or(0, |s| s.pending_live),
        "pending_live_metered": st.as_ref().map_or(0, |s| s.pending_live_metered),
        "catalog_fresh": catalog_fresh,
        "telemetry_this_board": telemetry_this_board,
        "telemetry_episodes": telemetry_episodes,
        "active_alerts": active_alerts,
    })
}

fn read_catalog_meta(dir: &Path) -> (u64, bool) {
    let path = dir.join("catalog-v1.json");
    let Ok(meta) = fs::metadata(&path) else {
        return (0, false);
    };
    if !meta.is_file() {
        return (0, false);
    }
    let Ok(text) = fs::read_to_string(&path) else {
        return (0, false);
    };
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let Ok(val) = serde_json::from_str::<Value>(stripped) else {
        return (0, false);
    };
    let pending = val.get("pending").and_then(Value::as_u64).unwrap_or(0);
    let now_secs = now_unix_secs() as i64;
    let fresh = val.get("version").and_then(Value::as_u64) == Some(1)
        && meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .is_some_and(|mtime| {
                let age = now_secs.saturating_sub(mtime);
                (0..CATALOG_MAX_AGE_SECS).contains(&age)
            });
    (pending, fresh)
}

/// Captures and ingests a task outcome receipt when the task has attached `horizon_meta` or
/// `horizon.auto` is enabled. Returns `Ok(None)` when capture is inactive for this task.
pub fn capture_outcome(
    db: &Board,
    id: u32,
    resolution: &str,
    verdict: Option<&str>,
    evidence: Option<&str>,
    pre_worktree: Option<&Path>,
) -> Result<Option<EmitSummary>> {
    let meta = task_meta(db, id);
    if meta.is_none() && !auto_enabled(db) {
        return Ok(None);
    }

    let (provider, model, effort, account, parent, session_raw, isolated, stopped, created, prompt): (
        String,
        String,
        String,
        String,
        Option<u32>,
        String,
        i64,
        i64,
        i64,
        String,
    ) = db
        .conn()
        .query_row(
            "SELECT provider, model, effort, account, parent, session, isolated, stopped, created, prompt FROM tasks WHERE id=?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            },
        )
        .optional()?
        .with_context(|| format!("Task #{id} not found for LongHoriZen capture"))?;

    let runs = db.runs().unwrap_or_default();
    let mut active_total: u64 = 0;
    let mut has_active = false;
    let mut task_runs = Vec::new();
    for run in runs.iter().filter(|r| r.task == id && !r.lost) {
        if let Some(ended) = run.ended {
            active_total = active_total.saturating_add(ended.saturating_sub(run.started));
            has_active = true;
            task_runs.push((run.provider.as_str(), run.dir.as_str(), run.started, ended));
        }
    }
    let active_seconds = has_active.then_some(active_total);
    let quota_delta_bps = compute_quota_delta_bps(&task_runs);

    let turns_count = db.turns(id, 1000).ok().and_then(|t| {
        let len = t.len() as u64;
        (len > 0).then_some(len)
    });

    let attachment: Option<HorizonAttachment> = meta.and_then(|v| serde_json::from_value(v).ok());

    let worktree_path = pre_worktree.map(Path::to_path_buf).or_else(|| {
        if isolated != 0 {
            let wt = session::folder(&db.project, id);
            wt.is_dir().then_some(wt)
        } else {
            None
        }
    });

    let session_id = {
        let trimmed = session_raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };

    let usage_source_path = db
        .fact(id, "transcript.path")
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_file());

    let config_dir = if !account.trim().is_empty() && !provider.trim().is_empty() {
        home::account(&account, &provider)
            .ok()
            .map(|a| a.dir)
            .filter(|d| !d.trim().is_empty())
            .map(PathBuf::from)
    } else {
        None
    };

    let parsed_resolution_norm = normalize_resolution_name(resolution)?;
    let human_review = verdict.map(|raw_v| {
        let norm = normalize_verdict(raw_v);
        let default_ev = if parsed_resolution_norm == "discarded" && norm == "fail" {
            "discarded: miss"
        } else if norm == "pass" {
            "human pass"
        } else {
            "human miss"
        };
        let ev_text: String = evidence
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_ev)
            .chars()
            .take(MAX_EVIDENCE_CHARS)
            .collect();
        HumanReviewInput {
            verdict: norm.to_string(),
            reviewer: Some("human/operator".to_string()),
            evidence: ev_text,
        }
    });

    let checks_status = match db.fact(id, "checks.state").ok().flatten().as_deref() {
        Some("passed") => Some("passed".to_string()),
        Some("failed") => Some("failed".to_string()),
        _ => None,
    };

    let now_secs = now_unix_secs();
    let created_at = (created > 0).then(|| format_rfc3339_utc(created as u64));
    let resolved_at = Some(format_rfc3339_utc(now_secs));
    let elapsed_seconds = (created > 0).then(|| now_secs.saturating_sub(created as u64));
    let served_model_fact = db
        .fact(id, "served_model")
        .ok()
        .flatten()
        .or_else(|| db.fact(id, "model.served").ok().flatten())
        .and_then(|s| opt_non_empty(&s));

    let diff_stats = worktree_path
        .as_deref()
        .and_then(|wt| read_anonymized_diff_stats(wt));

    let input = TaskOutcomeInput {
        task_id: id.to_string(),
        parent_id: parent.map(|p| p.to_string()),
        repo_path: db.project.clone(),
        provider: if provider.trim().is_empty() {
            "unknown".to_string()
        } else {
            provider.clone()
        },
        requested_model: opt_non_empty(&model),
        served_model: served_model_fact,
        requested_effort: opt_non_empty(&effort),
        worktree_path,
        session_id,
        config_dir,
        usage_source_path,
        prompt: prompt.clone(),
        attachment,
        active_seconds,
        elapsed_seconds,
        quota_delta_bps,
        turns_count,
        checks_status,
        interrupted: stopped != 0,
        resolution: serde_json::from_value(Value::String(parsed_resolution_norm.to_string()))
            .context("Failed to construct horizon resolution")?,
        human_review,
        created_at,
        resolved_at,
        profile: None,
        source: None,
        db_path: None,
    };

    let dir = horizon_dir();
    let summary = longhorizen_embed::emit_and_ingest(input, &dir)?;

    // Also append a rich anonymized lifecycle telemetry episode for algorithm & methodology analysis.
    if let Err(err) = record_settled_telemetry(
        db,
        id,
        parsed_resolution_norm,
        verdict.map(normalize_verdict),
        Some(&summary),
        diff_stats,
        &dir,
    ) {
        eprintln!("LongHoriZen telemetry warning for #{id}: {err:#}");
    }
    Ok(Some(summary))
}

/// Non-fatal wrapper around [`capture_outcome`]: warns to stderr and never blocks caller flows.
pub fn capture_outcome_warn(
    db: &Board,
    id: u32,
    resolution: &str,
    verdict: Option<&str>,
    evidence: Option<&str>,
    pre_worktree: Option<&Path>,
) {
    if let Err(err) = capture_outcome(db, id, resolution, verdict, evidence, pre_worktree) {
        eprintln!("LongHoriZen capture warning for #{id}: {err:#}");
    }
}

/// Passively records a pre-execution shadow prediction and `task_queued` telemetry episode when
/// `horizon.auto` is enabled. Instant no-op when disabled; warn-only on errors.
pub fn observe_queued_warn(db: &Board, id: u32) {
    if !auto_enabled(db) {
        return;
    }
    if let Err(err) = observe_lifecycle_event(db, id, "task_queued") {
        eprintln!("LongHoriZen passive queue warning for #{id}: {err:#}");
    }
}

/// Passively records a `task_started` telemetry episode (queue wait, attempt, escalations) when
/// `horizon.auto` is enabled. Instant no-op when disabled; warn-only on errors.
pub fn observe_started_warn(db: &Board, id: u32) {
    if !auto_enabled(db) {
        return;
    }
    if let Err(err) = observe_lifecycle_event(db, id, "task_started") {
        eprintln!("LongHoriZen passive start warning for #{id}: {err:#}");
    }
}

/// Passively records a mid-lifecycle control event (`task_requeued`, `task_switched`, `task_stopped`)
/// when `horizon.auto` is enabled. Instant no-op when disabled; warn-only on errors.
pub fn observe_control_warn(db: &Board, id: u32, event_kind: &str) {
    if !auto_enabled(db) {
        return;
    }
    if let Err(err) = observe_lifecycle_event(db, id, event_kind) {
        eprintln!("LongHoriZen passive control warning for #{id}: {err:#}");
    }
}

/// Passively records a cancelled `task_settled` telemetry episode before a task is deleted when
/// `horizon.auto` is enabled and no settled episode was recorded yet.
pub fn observe_deleted_warn(db: &Board, id: u32) {
    if !auto_enabled(db) {
        return;
    }
    let dir = horizon_dir();
    let path = telemetry_path(&dir, &db.project);
    let existing = settled_task_ids_in_file(&path);
    if existing.contains(&id) {
        return;
    }
    if let Err(err) = record_settled_telemetry(db, id, "cancelled", None, None, None, &dir) {
        eprintln!("LongHoriZen passive delete warning for #{id}: {err:#}");
    }
}

/// Normalizes resolution string to the canonical `longhorizen_core::types::Resolution` name.
fn normalize_resolution_name(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "finished" | "finish" => Ok("finished"),
        "merged" | "merge" => Ok("merged"),
        "done" => Ok("done"),
        "cancelled" | "cancel" => Ok("cancelled"),
        "discarded" | "discard" => Ok("discarded"),
        other => bail!("Unknown horizon resolution {other:?}"),
    }
}

fn normalize_verdict(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "pass" | "passed" => "pass",
        _ => "fail",
    }
}

fn compute_quota_delta_bps(runs: &[(&str, &str, u64, u64)]) -> Option<i32> {
    let mut total_pts = 0.0_f64;
    let mut measured = false;
    for &(provider, dir, started, ended) in runs {
        let lines = history::read(provider, dir);
        let start = lines
            .iter()
            .rev()
            .find(|l| l.at <= started && started - l.at <= history::NEAR)
            .or_else(|| lines.iter().find(|l| l.at >= started && l.at - started <= 120));
        let end = lines
            .iter()
            .find(|l| l.at >= ended && l.at - ended <= history::NEAR);
        let (Some(start), Some(end)) = (start, end) else {
            continue;
        };
        if !start.email.is_empty() && !end.email.is_empty() && start.email != end.email {
            continue;
        }
        let Some(sw) = start
            .windows
            .iter()
            .find(|w| history::name(w).eq_ignore_ascii_case("5-hour"))
            .or_else(|| start.windows.first())
        else {
            continue;
        };
        let Some(ew) = end
            .windows
            .iter()
            .find(|w| w.minutes == sw.minutes && w.of == sw.of)
        else {
            continue;
        };
        let s_used = if sw.resets.is_some_and(|r| r <= started) {
            0.0
        } else if sw.resets.is_some_and(|r| r <= end.at) || ew.used < sw.used {
            continue;
        } else {
            sw.used
        };
        let delta = ew.used - s_used;
        if delta.is_finite() {
            total_pts += delta;
            measured = true;
        }
    }
    if !measured || !total_pts.is_finite() {
        return None;
    }
    let scaled = (total_pts * 100.0).round();
    if scaled < f64::from(-MAX_QUOTA_DELTA_BPS) || scaled > f64::from(MAX_QUOTA_DELTA_BPS) {
        return None;
    }
    Some(scaled as i32)
}

fn opt_non_empty(s: &str) -> Option<String> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Converts unix epoch seconds to RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
fn format_rfc3339_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// CLI handler for `entomatica horizon <subcommand> ...`.
pub fn cli_horizon(db: &mut Board, args: &[String]) -> Result<i32> {
    let Some((sub, rest)) = args.split_first() else {
        bail!(
            "Use horizon status|toggle|preview|advise|control|insights|backfill|queue|local|attach|brief|pending|review|suggest ..."
        );
    };
    let dir = horizon_dir();
    match sub.as_str() {
        "status" => {
            let p = MiniArgs::parse(rest, &[], &["json"])?;
            ensure!(p.rest.is_empty(), "Use horizon status [--json]");
            let val = status_value(db);
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!(
                    "LongHoriZen: {} (auto={}, fresh={}, through={}, advice_buckets={}, pending={}, pending_live={}, pending_live_metered={})",
                    if val["enabled"] == true { "enabled" } else { "off" },
                    val["auto"],
                    val["catalog_fresh"],
                    val["through"].as_i64().map_or_else(|| "none".to_string(), |n| n.to_string()),
                    val["buckets_with_advice"],
                    val["pending"],
                    val["pending_live"],
                    val["pending_live_metered"],
                );
            }
            Ok(0)
        }
        "toggle" => {
            let p = MiniArgs::parse(rest, &[], &["on", "off", "json"])?;
            ensure!(p.rest.is_empty(), "Use horizon toggle [--on|--off] [--json]");
            ensure!(!(p.has("on") && p.has("off")), "Use either --on or --off, not both");
            let next = if p.has("on") {
                true
            } else if p.has("off") {
                false
            } else {
                !auto_enabled(db)
            };
            set_auto(db, next)?;
            let val = status_value(db);
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!("LongHoriZen auto-capture is now {}", if next { "ON" } else { "OFF" });
            }
            Ok(0)
        }
        "preview" => {
            let p = MiniArgs::parse(rest, &["prompt-file", "selection-json"], &["json"])?;
            let prompt_file = p.req("prompt-file", "horizon preview --prompt-file PATH [--selection-json JSON] [--json]")?;
            let prompt = fs::read_to_string(&prompt_file)
                .with_context(|| format!("Could not read prompt file {prompt_file}"))?;
            let selection = parse_selection_opt(p.get("selection-json").as_deref())?;
            let plan = longhorizen_embed::plan(&prompt, selection, &dir)?;
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&plan)?);
            } else {
                println!("{}\n\n{}\n{}", plan.plan, plan.advisory, plan.question);
            }
            Ok(0)
        }
        "queue" => {
            let p = MiniArgs::parse(
                rest,
                &["prompt-file", "question", "selection-json", "request-id"],
                &["json"],
            )?;
            let prompt_file = p.req("prompt-file", "horizon queue --prompt-file PATH --question TEXT [--selection-json JSON] [--request-id ID] [--json]")?;
            let question = p.req("question", "horizon queue --prompt-file PATH --question TEXT")?;
            let prompt = fs::read_to_string(&prompt_file)
                .with_context(|| format!("Could not read prompt file {prompt_file}"))?;
            let selection = parse_selection_opt(p.get("selection-json").as_deref())?;
            let path = longhorizen_embed::queue_question(
                &prompt,
                &question,
                selection,
                p.get("request-id").as_deref(),
                &dir,
            )?;
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&json!({ "queued": path }))?);
            } else {
                println!("Queued {}", path.display());
            }
            Ok(0)
        }
        "local" => {
            let p = MiniArgs::parse(rest, &["kind", "values", "preview", "request-id"], &["json"])?;
            let kind_raw = p.req("kind", "horizon local --kind remaining|tick --values CSV --preview CSV [--request-id ID] [--json]")?;
            let kind = match kind_raw.trim().to_ascii_lowercase().as_str() {
                "remaining" => LocalCheckKind::Remaining,
                "tick" => LocalCheckKind::Tick,
                other => bail!("Invalid --kind {other:?}. Use remaining or tick"),
            };
            let values = parse_i64_csv(&p.req("values", "--values CSV required")?, "--values")?;
            let preview = parse_i64_csv(&p.req("preview", "--preview CSV required")?, "--preview")?;
            let path = longhorizen_embed::save_local_check(
                kind,
                &values,
                &preview,
                p.get("request-id").as_deref(),
                &dir,
            )?;
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&json!({ "saved": path }))?);
            } else {
                println!("Saved local check {}", path.display());
            }
            Ok(0)
        }
        "attach" => {
            let p = MiniArgs::parse(rest, &["prompt-file", "raw-json"], &["json"])?;
            ensure!(
                p.rest.len() == 1,
                "Use horizon attach ID --prompt-file PATH --raw-json JSON [--json]"
            );
            let id_str = p.rest[0].trim_start_matches('#');
            let id: u32 = id_str.parse().context("Expected numeric task ID")?;
            let _ = db.task(id)?;
            let prompt_file = p.req("prompt-file", "--prompt-file PATH required")?;
            let raw_json = p.req("raw-json", "--raw-json JSON required")?;
            let prompt = fs::read_to_string(&prompt_file)
                .with_context(|| format!("Could not read prompt file {prompt_file}"))?;
            let raw: Value = serde_json::from_str(&raw_json).context("Invalid --raw-json")?;
            let selected = match raw.get("selected") {
                Some(v) if !v.is_null() => Some(
                    serde_json::from_value::<SelectionOverride>(v.clone())
                        .context("Invalid selected override in --raw-json")?,
                ),
                Some(_) => None,
                None if raw.get("family").is_some() => Some(
                    serde_json::from_value::<SelectionOverride>(raw.clone())
                        .context("Invalid selection override in --raw-json")?,
                ),
                None => None,
            };
            let reuse = raw.get("reuse").and_then(Value::as_u64);
            let advisory = match raw.get("advisory") {
                Some(v) if !v.is_null() => serde_json::from_value::<AdvisorySnapshot>(v.clone()).ok(),
                _ => None,
            };
            let att = longhorizen_embed::parse_attachment(selected, reuse, advisory, &prompt)
                .context("Prompt does not contain a valid [Long Horizon v1] attachment block")?;
            let val = serde_json::to_value(&att)?;
            set_task_meta(db, id, &val)?;
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!("Attached LongHoriZen metadata to #{id} (digest {})", &att.input_digest[..12.min(att.input_digest.len())]);
            }
            Ok(0)
        }
        "brief" => {
            let p = MiniArgs::parse(rest, &["family"], &["json"])?;
            let family_filter = p.get("family").map(|s| s.trim().to_ascii_lowercase());
            let val = read_brief(&dir, family_filter.as_deref())?;
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else {
                println!(
                    "LongHoriZen brief (through={}, buckets={})",
                    val["through"].as_i64().map_or_else(|| "none".to_string(), |n| n.to_string()),
                    val["buckets"].as_array().map_or(0, Vec::len),
                );
                if let Some(arr) = val["buckets"].as_array() {
                    for b in arr {
                        let key = b["bucket"].as_str().unwrap_or("");
                        let starts = b["starts"].as_u64().unwrap_or(0);
                        let passes = b["passes"].as_u64().unwrap_or(0);
                        let measured = b["measured"].as_u64().unwrap_or(0);
                        println!("  {key}: {passes}/{starts} passed, {measured} measured");
                    }
                }
            }
            Ok(0)
        }
        "pending" => {
            let p = MiniArgs::parse(rest, &[], &["live", "json"])?;
            let items = read_pending(&dir, p.has("live"))?;
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&items)?);
            } else if items.is_empty() {
                println!("No pending submissions awaiting review.");
            } else {
                for item in &items {
                    println!(
                        "seq {}  {}  {}  model={}  tokens={}",
                        item["seq"],
                        item["project"].as_str().unwrap_or(""),
                        item["task"].as_str().unwrap_or(""),
                        item["served_model"].as_str().unwrap_or("unknown"),
                        item["tokens_measured"].as_u64().map_or_else(|| "-".to_string(), |t| t.to_string()),
                    );
                }
            }
            Ok(0)
        }
        "review" => {
            let p = MiniArgs::parse(rest, &["evidence"], &["json"])?;
            ensure!(
                p.rest.len() == 2,
                "Use horizon review SEQ pass|fail|environment --evidence TEXT [--json]"
            );
            let seq: i64 = p.rest[0].parse().context("Expected numeric event seq")?;
            let verdict = p.rest[1].trim().to_ascii_lowercase();
            ensure!(
                matches!(verdict.as_str(), "pass" | "fail" | "environment"),
                "Invalid verdict {verdict:?}. Use pass, fail, or environment"
            );
            let evidence = p.req("evidence", "horizon review SEQ pass|fail|environment --evidence TEXT")?;
            let ev_trimmed = evidence.trim();
            ensure!(!ev_trimmed.is_empty(), "--evidence cannot be empty");
            ensure!(
                ev_trimmed.chars().count() <= MAX_EVIDENCE_CHARS,
                "--evidence must be at most {MAX_EVIDENCE_CHARS} characters"
            );
            let new_seq = write_review_event(&dir, seq, &verdict, ev_trimmed)?;
            if p.has("json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "seq": new_seq,
                        "ref": seq,
                        "verdict": verdict,
                    }))?
                );
            } else {
                println!("Recorded review seq {new_seq} for submission {seq} ({verdict})");
            }
            Ok(0)
        }
        "suggest" => {
            let p = MiniArgs::parse(rest, &["family", "complexity", "difficulty"], &["json"])?;
            let family = p.req("family", "horizon suggest --family F --complexity 1-5 --difficulty 1-5 [--json]")?
                .trim()
                .to_ascii_lowercase();
            let c: u8 = p.req("complexity", "--complexity 1-5 required")?.parse().context("Invalid --complexity")?;
            let d: u8 = p.req("difficulty", "--difficulty 1-5 required")?.parse().context("Invalid --difficulty")?;
            ensure!((1..=5).contains(&c) && (1..=5).contains(&d), "complexity and difficulty must be 1..=5");
            let val = read_suggest(&dir, &family, c, d);
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&val)?);
            } else if let Some(s) = val.get("suggestion").and_then(Value::as_object) {
                println!(
                    "{family}/{c}/{d}: {} {} ({}/{} passed)",
                    s.get("model").and_then(Value::as_str).unwrap_or("unknown"),
                    s.get("effort").and_then(Value::as_str).unwrap_or("unknown"),
                    s.get("passed").and_then(Value::as_u64).unwrap_or(0),
                    s.get("starts").and_then(Value::as_u64).unwrap_or(0),
                );
            } else {
                println!(
                    "{family}/{c}/{d}: no suggestion ({})",
                    val["reason"].as_str().unwrap_or("no matching data")
                );
            }
            Ok(0)
        }
        "advise" => {
            let p = MiniArgs::parse(rest, &["prompt-file", "task", "selection-json"], &["json"])?;
            let selection = parse_selection_opt(p.get("selection-json").as_deref())?;
            let (prompt, has_parent, depends_on_count) = if let Some(tid_raw) = p.get("task") {
                let id: u32 = tid_raw
                    .trim_start_matches('#')
                    .parse()
                    .context("Invalid --task ID")?;
                let task = db.task(id)?;
                (
                    task.prompt,
                    task.parent.is_some(),
                    u16::try_from(task.needs.len()).unwrap_or(u16::MAX),
                )
            } else {
                let prompt_file = p.req(
                    "prompt-file",
                    "horizon advise (--prompt-file PATH | --task ID) [--selection-json JSON] [--json]",
                )?;
                let prompt = fs::read_to_string(&prompt_file)
                    .with_context(|| format!("Could not read prompt file {prompt_file}"))?;
                (prompt, false, 0)
            };
            let decision = advise_prompt(&prompt, selection, has_parent, depends_on_count, &dir)?;
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&decision)?);
            } else {
                let rec = match (&decision.recommended_model, &decision.recommended_effort) {
                    (Some(m), Some(e)) => format!("{m} ({e})"),
                    _ => format!(
                        "hold ({})",
                        decision.hold_reason.as_deref().unwrap_or("sparse_evidence")
                    ),
                };
                println!(
                    "LongHoriZen advise [{}] {} · horizon={} · queue={} · checkpoint_turns={} · pick={}\n  {}",
                    decision.policy,
                    decision.bucket_key,
                    decision.horizon_class.as_str(),
                    decision.queue_strategy.as_str(),
                    decision.checkpoint_turn_budget,
                    rec,
                    decision.rationale,
                );
            }
            Ok(0)
        }
        "control" => {
            let p = MiniArgs::parse(rest, &[], &["json"])?;
            ensure!(p.rest.is_empty(), "Use horizon control [--json]");
            let directives = evaluate_board_controls(db);
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&directives)?);
            } else if directives.is_empty() {
                println!("No active or review tasks to evaluate.");
            } else {
                for d in &directives {
                    println!(
                        "#{} [{}] {} — {}",
                        d.task_id,
                        d.signal.as_str(),
                        d.reason,
                        d.action
                    );
                }
            }
            Ok(0)
        }
        "insights" => {
            let p = MiniArgs::parse(rest, &[], &["all-projects", "json"])?;
            ensure!(p.rest.is_empty(), "Use horizon insights [--all-projects] [--json]");
            let all = p.has("all-projects");
            let episodes = if all {
                read_all_telemetry(&dir)
            } else {
                read_telemetry_file(&telemetry_path(&dir, &db.project))
            };
            let insights = horizon_algo::compute_insights(&episodes);
            let controls = evaluate_board_controls(db);
            let status = status_value(db);
            let brief = read_brief(&dir, None)?;
            let payload = json!({
                "scope": if all { "all_projects" } else { "workspace" },
                "status": status,
                "insights": insights,
                "controls": controls,
                "catalog": brief,
            });
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                println!(
                    "LongHoriZen insights ({}, policy={}): {} settled ({} metered, {} graded: {} pass / {} miss)",
                    if all { "all projects" } else { "this workspace" },
                    insights.policy,
                    insights.settled_episodes,
                    insights.metered_episodes,
                    insights.verdict_episodes,
                    insights.passes,
                    insights.misses,
                );
                println!(
                    "  Turns: 1-turn={}, 2-3={}, 4+={} (tail share {}.{:02}%)",
                    insights.turn_1_count,
                    insights.turn_2_3_count,
                    insights.turn_4_plus_count,
                    insights.tail_turn_share_bps / 100,
                    insights.tail_turn_share_bps % 100,
                );
                println!(
                    "  Retries: {}.{:02}% · Interventions: {}.{:02}% · Limit hits: {}.{:02}%",
                    insights.retry_rate_bps / 100,
                    insights.retry_rate_bps % 100,
                    insights.intervention_rate_bps / 100,
                    insights.intervention_rate_bps % 100,
                    insights.limit_hit_rate_bps / 100,
                    insights.limit_hit_rate_bps % 100,
                );
                for g in &insights.top_evidence_gaps {
                    println!(
                        "  Gap {}: {} ep, {} unreviewed, {} retried — {}",
                        g.bucket_key, g.episodes, g.unreviewed, g.retried, g.next_step
                    );
                }
            }
            Ok(0)
        }
        "backfill" => {
            let p = MiniArgs::parse(rest, &[], &["json"])?;
            ensure!(p.rest.is_empty(), "Use horizon backfill [--json]");
            let report = backfill_settled_tasks(db, &dir)?;
            if p.has("json") {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "LongHoriZen backfill: captured {} new settled task(s), skipped {} already recorded ({} errors).",
                    report["captured"], report["skipped"], report["errors"]
                );
            }
            Ok(0)
        }
        other => bail!(
            "Unknown horizon subcommand {other:?}. Use status, toggle, preview, advise, control, insights, backfill, queue, local, attach, brief, pending, review, or suggest"
        ),
    }
}

fn read_catalog_json(dir: &Path) -> Option<Value> {
    let text = fs::read_to_string(dir.join("catalog-v1.json")).ok()?;
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(&text);
    serde_json::from_str(stripped).ok()
}

fn read_brief(dir: &Path, family_filter: Option<&str>) -> Result<Value> {
    let mut rows = Vec::new();
    let mut through = Value::Null;
    if let Some(cat) = read_catalog_json(dir) {
        if let Some(t) = cat.get("through") {
            through = t.clone();
        }
        if let Some(buckets) = cat.get("buckets").and_then(Value::as_object) {
            let mut keys: Vec<&String> = buckets.keys().collect();
            keys.sort();
            for key in keys {
                if let Some(fam) = family_filter {
                    let key_fam = key.split('/').next().unwrap_or("");
                    if !key_fam.eq_ignore_ascii_case(fam) {
                        continue;
                    }
                }
                let b = &buckets[key];
                rows.push(json!({
                    "bucket": key,
                    "starts": b.get("starts").and_then(Value::as_u64).unwrap_or(0),
                    "passes": b.get("passes").and_then(Value::as_u64).unwrap_or(0),
                    "measured": b.get("measured").and_then(Value::as_u64).unwrap_or(0),
                    "comparisons": b.get("comparisons").and_then(Value::as_u64).unwrap_or(0),
                    "suggestion": b.get("suggestion").cloned().unwrap_or(Value::Null),
                }));
            }
        }
    }
    Ok(json!({
        "through": through,
        "buckets": rows,
    }))
}

fn read_suggest(dir: &Path, family: &str, complexity: u8, difficulty: u8) -> Value {
    let key = format!("{family}/{complexity}/{difficulty}");
    let Some(cat) = read_catalog_json(dir) else {
        return json!({
            "bucket": key,
            "suggestion": Value::Null,
            "reason": "no catalog",
        });
    };
    let Some(bucket) = cat
        .get("buckets")
        .and_then(Value::as_object)
        .and_then(|m| m.get(&key))
    else {
        return json!({
            "bucket": key,
            "through": cat.get("through").cloned().unwrap_or(Value::Null),
            "suggestion": Value::Null,
            "reason": "no matching bucket",
        });
    };
    let suggestion = bucket.get("suggestion").cloned().unwrap_or(Value::Null);
    let reason = if suggestion.is_object() {
        Value::Null
    } else {
        bucket
            .get("reason")
            .cloned()
            .unwrap_or_else(|| json!("sparse evidence"))
    };
    json!({
        "bucket": key,
        "through": cat.get("through").cloned().unwrap_or(Value::Null),
        "starts": bucket.get("starts").and_then(Value::as_u64).unwrap_or(0),
        "passes": bucket.get("passes").and_then(Value::as_u64).unwrap_or(0),
        "measured": bucket.get("measured").and_then(Value::as_u64).unwrap_or(0),
        "suggestion": suggestion,
        "reason": reason,
    })
}

fn read_pending(dir: &Path, live_only: bool) -> Result<Vec<Value>> {
    let db_path = dir.join("research.sqlite3");
    if !db_path.is_file() {
        return Ok(Vec::new());
    }
    let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("Could not open {}", db_path.display()))?;
    let mut rev_stmt = conn.prepare("SELECT payload FROM events WHERE kind='review'")?;
    let mut reviewed_refs = HashSet::new();
    let rev_rows = rev_stmt.query_map([], |r| r.get::<_, String>(0))?;
    for row in rev_rows.flatten() {
        if let Ok(v) = serde_json::from_str::<Value>(&row) {
            if let Some(ref_seq) = v.get("ref").and_then(Value::as_i64) {
                reviewed_refs.insert(ref_seq);
            }
        }
    }
    let mut stmt = conn.prepare(
        "SELECT seq, project, task, kind, payload, received FROM events WHERE kind IN ('submit', 'recover') ORDER BY seq",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;
    let mut items = Vec::new();
    for row in rows {
        let (seq, project, task, kind, payload_str, received) = row?;
        if reviewed_refs.contains(&seq) {
            continue;
        }
        if live_only && project != "longhorizen" {
            continue;
        }
        let payload: Value = serde_json::from_str(&payload_str).unwrap_or(Value::Null);
        items.push(json!({
            "seq": seq,
            "project": project,
            "task": task,
            "kind": kind,
            "received": received,
            "served_model": payload.get("served_model").cloned().unwrap_or(Value::Null),
            "tokens_measured": payload.get("tokens_measured").cloned().unwrap_or(Value::Null),
            "resolution": payload.get("resolution").cloned().unwrap_or(Value::Null),
        }));
    }
    Ok(items)
}

fn write_review_event(dir: &Path, ref_seq: i64, verdict: &str, evidence: &str) -> Result<i64> {
    let db_path = dir.join("research.sqlite3");
    ensure!(db_path.is_file(), "LongHoriZen database not found at {}", db_path.display());
    let conn = Connection::open(&db_path)
        .with_context(|| format!("Could not open {}", db_path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(15))?;
    let target: Option<(String, String, String)> = conn
        .query_row(
            "SELECT project, task, kind FROM events WHERE seq=?1",
            [ref_seq],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((project, task, kind)) = target else {
        bail!("Submission seq {ref_seq} not found");
    };
    ensure!(
        kind == "submit" || kind == "recover",
        "Event seq {ref_seq} is '{kind}', not a submit/recover event"
    );
    let mut rev_stmt = conn.prepare(
        "SELECT payload FROM events WHERE project=?1 AND task=?2 AND kind='review'",
    )?;
    let existing = rev_stmt.query_map(params![project, task], |r| r.get::<_, String>(0))?;
    for row in existing.flatten() {
        if let Ok(v) = serde_json::from_str::<Value>(&row) {
            if v.get("ref").and_then(Value::as_i64) == Some(ref_seq) {
                bail!("Submission seq {ref_seq} is already reviewed");
            }
        }
    }
    let received = format_rfc3339_utc(now_unix_secs());
    let request_key = format!("{task}/review-{ref_seq}");
    let payload = json!({
        "evidence": evidence,
        "ref": ref_seq,
        "verdict": verdict,
    });
    let encoded = serde_json::to_string(&payload)?;
    conn.execute(
        "INSERT INTO events(project, task, kind, actor, received, request, payload) VALUES (?1, ?2, 'review', 'human/operator', ?3, ?4, ?5)",
        params![project, task, received, request_key, encoded],
    )?;
    Ok(conn.last_insert_rowid())
}

fn parse_selection_opt(raw: Option<&str>) -> Result<Option<SelectionOverride>> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let sel: SelectionOverride =
        serde_json::from_str(text).context("Invalid --selection-json payload")?;
    Ok(Some(sel))
}

fn parse_i64_csv(raw: &str, flag: &str) -> Result<Vec<i64>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for part in trimmed.split(',') {
        let p = part.trim();
        let n: i64 = p
            .parse()
            .with_context(|| format!("{flag}: invalid integer {p:?}"))?;
        out.push(n);
    }
    Ok(out)
}

struct MiniArgs {
    values: Map<String, Value>,
    switches: HashSet<String>,
    rest: Vec<String>,
}

impl MiniArgs {
    fn parse(args: &[String], valued: &[&str], switches: &[&str]) -> Result<Self> {
        let mut values = Map::new();
        let mut switch_set = HashSet::new();
        let mut rest = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if let Some(name) = arg.strip_prefix("--") {
                if switches.contains(&name) {
                    switch_set.insert(name.to_string());
                } else if valued.contains(&name) {
                    i += 1;
                    let val = args
                        .get(i)
                        .with_context(|| format!("--{name} needs a value"))?;
                    values.insert(name.to_string(), Value::String(val.clone()));
                } else {
                    bail!("Unknown option --{name} for horizon command");
                }
            } else {
                rest.push(arg.clone());
            }
            i += 1;
        }
        Ok(Self {
            values,
            switches: switch_set,
            rest,
        })
    }

    fn get(&self, name: &str) -> Option<String> {
        self.values
            .get(name)
            .and_then(Value::as_str)
            .map(ToString::to_string)
    }

    fn req(&self, name: &str, usage: &str) -> Result<String> {
        self.get(name).with_context(|| format!("Missing --{name}. {usage}"))
    }

    fn has(&self, name: &str) -> bool {
        self.switches.contains(name)
    }
}

// ---- Passive telemetry, shadow-mode advisory, live controls & backfill --------------------------

fn telemetry_dir(dir: &Path) -> PathBuf {
    dir.join("telemetry")
}

fn telemetry_path(dir: &Path, project: &Path) -> PathBuf {
    let hash = longhorizen_embed::project_hash(project);
    telemetry_dir(dir).join(format!("{hash}.jsonl"))
}

fn count_jsonl_lines(path: &Path) -> u64 {
    let Ok(file) = fs::File::open(path) else {
        return 0;
    };
    BufReader::new(file)
        .lines()
        .filter_map(Result::ok)
        .filter(|l| !l.trim().is_empty())
        .count() as u64
}

fn count_all_telemetry_lines(dir: &Path) -> u64 {
    let tdir = telemetry_dir(dir);
    let Ok(entries) = fs::read_dir(&tdir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            total = total.saturating_add(count_jsonl_lines(&p));
        }
    }
    total
}

fn read_telemetry_file(path: &Path) -> Vec<TelemetryEpisode> {
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in BufReader::new(file).lines().flatten() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(ep) = serde_json::from_str::<TelemetryEpisode>(trimmed) {
            out.push(ep);
        }
    }
    out
}

fn read_all_telemetry(dir: &Path) -> Vec<TelemetryEpisode> {
    let tdir = telemetry_dir(dir);
    let Ok(entries) = fs::read_dir(&tdir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for p in paths {
        out.extend(read_telemetry_file(&p));
    }
    out
}

fn settled_task_ids_in_file(path: &Path) -> HashSet<u32> {
    read_telemetry_file(path)
        .into_iter()
        .filter(|e| e.event_kind == "task_settled")
        .map(|e| e.task_id)
        .collect()
}

fn append_telemetry_episode(dir: &Path, project: &Path, episode: &TelemetryEpisode) -> Result<()> {
    let tdir = telemetry_dir(dir);
    fs::create_dir_all(&tdir)?;
    let path = telemetry_path(dir, project);
    let line = serde_json::to_string(episode)?;
    let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(f, "{line}")?;
    Ok(())
}

fn classify_bucket_for_prompt(
    prompt: &str,
    selection: Option<SelectionOverride>,
    has_parent: bool,
    dir: &Path,
) -> Result<BucketSpec> {
    let plan = longhorizen_embed::plan(prompt, selection, dir)?;
    let val = serde_json::to_value(&plan.bucket)?;
    let role_raw = val
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let role = if role_raw == "unknown" {
        if has_parent { "delegated" } else { "standalone" }
    } else {
        role_raw
    };
    let sources_raw = val
        .get("sources")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let sources = if sources_raw == "unknown" {
        "single"
    } else {
        sources_raw
    };
    Ok(BucketSpec {
        family: val
            .get("family")
            .and_then(Value::as_str)
            .unwrap_or("general")
            .to_string(),
        operation: val
            .get("operation")
            .and_then(Value::as_str)
            .unwrap_or("transform")
            .to_string(),
        complexity: val
            .get("complexity")
            .and_then(Value::as_u64)
            .and_then(|n| u8::try_from(n).ok())
            .unwrap_or(2)
            .clamp(1, 5),
        difficulty: val
            .get("difficulty")
            .and_then(Value::as_u64)
            .and_then(|n| u8::try_from(n).ok())
            .unwrap_or(2)
            .clamp(1, 5),
        role: role.to_string(),
        sources: sources.to_string(),
    })
}

fn read_provider_headroom() -> Vec<ProviderHeadroom> {
    let Value::Array(rows) = usage::rows() else {
        return Vec::new();
    };
    let now_secs = now_unix_secs();
    let mut by_provider: BTreeMap<String, (bool, bool, Option<u8>)> = BTreeMap::new();
    for row in rows {
        let Some(provider) = row.get("provider").and_then(Value::as_str) else {
            continue;
        };
        if provider.is_empty() {
            continue;
        }
        let missing = row.get("missing").and_then(Value::as_bool).unwrap_or(false);
        let signed_in = row.get("signed_in").and_then(Value::as_bool);
        let avail = !missing && signed_in != Some(false);
        let mut row_min_rem: Option<u8> = None;
        let mut row_capped = false;
        if let Some(windows) = row.get("windows").and_then(Value::as_array) {
            for w in windows {
                let resets = w.get("resets").and_then(Value::as_u64);
                if resets.is_some_and(|r| r <= now_secs) {
                    continue;
                }
                let Some(used) = w.get("used").and_then(Value::as_f64) else {
                    continue;
                };
                if !used.is_finite() {
                    continue;
                }
                let rem = (100.0 - used.clamp(0.0, 100.0)).round() as u8;
                if rem == 0 {
                    row_capped = true;
                }
                row_min_rem = Some(row_min_rem.map_or(rem, |prev| prev.min(rem)));
            }
        }
        let entry = by_provider
            .entry(provider.to_string())
            .or_insert((false, true, None));
        if avail {
            entry.0 = true;
            if !row_capped {
                entry.1 = false;
            }
            if let Some(rem) = row_min_rem {
                entry.2 = Some(entry.2.map_or(rem, |best| best.max(rem)));
            }
        }
    }
    by_provider
        .into_iter()
        .map(|(provider, (available, all_capped, best_rem))| ProviderHeadroom {
            provider,
            remaining_pct: best_rem,
            capped: available && all_capped && best_rem == Some(0),
            available,
        })
        .collect()
}

fn candidate_from_catalog_suggestion(s: &Value) -> Option<CandidateEvidence> {
    let obj = s.as_object()?;
    let model = obj.get("model")?.as_str()?.trim().to_string();
    let effort = obj
        .get("effort")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .trim()
        .to_string();
    let starts = obj.get("starts").and_then(Value::as_u64).unwrap_or(0);
    let passed = obj.get("passed").and_then(Value::as_u64).unwrap_or(0);
    let first_call_tokens = obj.get("first_call_tokens").and_then(Value::as_u64);
    let mean_followup_tokens = obj
        .get("mean_additional_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            obj.get("recovery")
                .and_then(|r| r.get("mean_when_retried"))
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| v.round() as u64)
        });
    let tokens_per_accept = obj.get("tokens_per_accept").and_then(Value::as_u64);
    let retry_rate_bps = obj
        .get("recovery")
        .and_then(|r| r.get("retry_rate"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| (v.clamp(0.0, 1.0) * 10_000.0).round() as u32)
        .unwrap_or(0);
    let hold = obj
        .get("hold")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let provider = horizon_algo::infer_provider_from_model(&model).to_string();
    Some(CandidateEvidence {
        provider,
        model,
        effort,
        starts,
        passed,
        first_call_tokens,
        mean_followup_tokens,
        tokens_per_accept,
        intervention_rate_bps: 0,
        retry_rate_bps,
        hold,
    })
}

fn telemetry_candidates_for_bucket(
    episodes: &[TelemetryEpisode],
    bucket_key: &str,
    scope_key: Option<&str>,
) -> Vec<CandidateEvidence> {
    #[derive(Default)]
    struct Agg {
        starts: u64,
        passed: u64,
        metered: u64,
        tokens_sum: u64,
        accepted_metered: u64,
        interventions: u64,
        retried: u64,
    }
    let mut map: BTreeMap<(String, String, String), Agg> = BTreeMap::new();
    for ep in episodes {
        if ep.event_kind != "task_settled" || ep.interrupted {
            continue;
        }
        let ep_bucket = format!("{}/{}/{}", ep.family, ep.complexity, ep.difficulty);
        if ep_bucket != bucket_key {
            continue;
        }
        if let Some(want_scope) = scope_key {
            let ep_scope = format!("{}/{}/{}", ep.operation, ep.role, ep.sources);
            if ep_scope != want_scope {
                continue;
            }
        }
        let Some(verdict) = ep.verdict.as_deref() else {
            continue;
        };
        if verdict != "pass" && verdict != "fail" {
            continue;
        }
        let Some(model) = ep
            .served_model
            .as_deref()
            .or(ep.requested_model.as_deref())
            .filter(|m| !m.is_empty() && *m != "unknown")
        else {
            continue;
        };
        let effort = ep
            .effort
            .as_deref()
            .filter(|e| !e.is_empty())
            .unwrap_or("unknown");
        let a = map
            .entry((ep.provider.clone(), model.to_string(), effort.to_string()))
            .or_default();
        a.starts = a.starts.saturating_add(1);
        if verdict == "pass" {
            a.passed = a.passed.saturating_add(1);
        }
        if ep.human_interventions > 0 {
            a.interventions = a.interventions.saturating_add(1);
        }
        if ep.attempts > 1 {
            a.retried = a.retried.saturating_add(1);
        }
        if let Some(toks) = ep.tokens_total {
            a.metered = a.metered.saturating_add(1);
            a.tokens_sum = a.tokens_sum.saturating_add(toks);
            if verdict == "pass" {
                a.accepted_metered = a.accepted_metered.saturating_add(1);
            }
        }
    }
    map.into_iter()
        .map(|((provider, model, effort), a)| {
            let tpa = (a.metered == a.starts && a.accepted_metered > 0)
                .then(|| a.tokens_sum / a.accepted_metered);
            let mean_first = (a.metered > 0).then(|| a.tokens_sum / a.metered);
            CandidateEvidence {
                provider,
                model,
                effort,
                starts: a.starts,
                passed: a.passed,
                first_call_tokens: mean_first,
                mean_followup_tokens: None,
                tokens_per_accept: tpa,
                intervention_rate_bps: horizon_algo::ratio_bps(a.interventions, a.starts),
                retry_rate_bps: horizon_algo::ratio_bps(a.retried, a.starts),
                hold: None,
            }
        })
        .collect()
}

fn advise_prompt(
    prompt: &str,
    selection: Option<SelectionOverride>,
    has_parent: bool,
    depends_on_count: u16,
    dir: &Path,
) -> Result<RouteDecision> {
    let bucket = classify_bucket_for_prompt(prompt, selection, has_parent, dir)?;
    let shape = horizon_algo::classify_prompt_shape(prompt, has_parent, depends_on_count);
    let bucket_key = bucket.bucket_key();
    let scope_key = bucket.scope_key();
    let all_tel = read_all_telemetry(dir);

    let mut exact_cands = telemetry_candidates_for_bucket(&all_tel, &bucket_key, Some(&scope_key));
    let mut family_cands = telemetry_candidates_for_bucket(&all_tel, &bucket_key, None);
    let mut neighbor_cands = Vec::new();
    let neighbors =
        horizon_algo::neighbor_bucket_keys(&bucket.family, bucket.complexity, bucket.difficulty);
    for nk in &neighbors {
        neighbor_cands.extend(telemetry_candidates_for_bucket(&all_tel, nk, None));
    }

    if let Some(cat) = read_catalog_json(dir) {
        if let Some(buckets) = cat.get("buckets").and_then(Value::as_object) {
            if let Some(b) = buckets.get(&bucket_key) {
                if let Some(s) = b
                    .get("scopes")
                    .and_then(|sc| sc.get(&scope_key))
                    .and_then(|s| s.get("suggestion"))
                    .and_then(candidate_from_catalog_suggestion)
                {
                    exact_cands.push(s);
                }
                if let Some(s) = b
                    .get("suggestion")
                    .and_then(candidate_from_catalog_suggestion)
                {
                    family_cands.push(s);
                }
            }
            for nk in &neighbors {
                if let Some(s) = buckets
                    .get(nk)
                    .and_then(|b| b.get("suggestion"))
                    .and_then(candidate_from_catalog_suggestion)
                {
                    neighbor_cands.push(s);
                }
            }
        }
    }

    let headroom = read_provider_headroom();
    Ok(horizon_algo::route_task(
        &bucket,
        &shape,
        &exact_cands,
        &family_cands,
        &neighbor_cands,
        &headroom,
    ))
}

struct TrajectoryStats {
    attempts: u32,
    model_switches: u32,
    effort_escalations: u32,
    provider_switches: u32,
    limit_hits: u32,
    human_interventions: u32,
    checks_passed: u32,
    checks_failed: u32,
    child_count: u32,
    distinct_child_providers: u32,
    queue_wait_secs: Option<u64>,
    active_secs: Option<u64>,
    turns: u64,
}

fn read_trajectory_stats(db: &Board, id: u32, created: i64) -> TrajectoryStats {
    let mut attempts: u32 = db
        .conn()
        .query_row("SELECT attempt FROM tasks WHERE id=?1", [id], |r| r.get(0))
        .unwrap_or(0);
    let mut model_switches = 0u32;
    let mut effort_escalations = 0u32;
    let mut provider_switches = 0u32;
    let mut limit_hits = 0u32;
    let mut human_interventions = 0u32;
    let mut checks_passed = 0u32;
    let mut checks_failed = 0u32;

    if let Ok(mut stmt) = db
        .conn()
        .prepare("SELECT kind, data FROM events WHERE task=?1 ORDER BY id")
    {
        if let Ok(rows) = stmt.query_map([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        }) {
            for (kind, data) in rows.flatten() {
                match kind.as_str() {
                    "attention" if data == "asked" => {
                        human_interventions = human_interventions.saturating_add(1);
                    }
                    "limit" => {
                        limit_hits = limit_hits.saturating_add(1);
                    }
                    "checks" => {
                        if data == "passed" {
                            checks_passed = checks_passed.saturating_add(1);
                        } else {
                            checks_failed = checks_failed.saturating_add(1);
                        }
                    }
                    "continue" => {
                        if data.contains("\"mode\":\"switch\"") {
                            provider_switches = provider_switches.saturating_add(1);
                        }
                    }
                    "edit" => {
                        if data.contains("model") {
                            model_switches = model_switches.saturating_add(1);
                        }
                        if data.contains("effort") {
                            effort_escalations = effort_escalations.saturating_add(1);
                        }
                        if data.contains("provider") {
                            provider_switches = provider_switches.saturating_add(1);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    let runs = db.runs().unwrap_or_default();
    let mut first_started: Option<u64> = None;
    let mut active_total = 0u64;
    let mut has_active = false;
    let mut run_providers: HashSet<String> = HashSet::new();
    let mut run_count = 0u32;
    for run in runs.iter().filter(|r| r.task == id && !r.lost) {
        run_count = run_count.saturating_add(1);
        if !run.provider.is_empty() {
            run_providers.insert(run.provider.clone());
        }
        first_started = Some(first_started.map_or(run.started, |prev| prev.min(run.started)));
        if let Some(ended) = run.ended {
            active_total = active_total.saturating_add(ended.saturating_sub(run.started));
            has_active = true;
        }
    }
    if run_count > attempts {
        attempts = run_count;
    }
    if run_providers.len() > 1 {
        provider_switches = provider_switches.max((run_providers.len() - 1) as u32);
    }
    let queue_wait_secs = if created > 0 {
        first_started.map(|s| s.saturating_sub(created as u64))
    } else {
        None
    };

    let turns = db
        .turns(id, 1000)
        .map(|t| t.len() as u64)
        .unwrap_or(0);

    let (child_count, distinct_child_providers) = db
        .conn()
        .query_row(
            "SELECT COUNT(*), COUNT(DISTINCT NULLIF(provider, '')) FROM tasks WHERE parent=?1",
            [id],
            |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?)),
        )
        .unwrap_or((0, 0));

    TrajectoryStats {
        attempts,
        model_switches,
        effort_escalations,
        provider_switches,
        limit_hits,
        human_interventions,
        checks_passed,
        checks_failed,
        child_count,
        distinct_child_providers,
        queue_wait_secs,
        active_secs: has_active.then_some(active_total),
        turns,
    }
}

fn read_or_compute_prediction(
    db: &Board,
    id: u32,
    prompt: &str,
    has_parent: bool,
    depends_on_count: u16,
    dir: &Path,
) -> Option<RouteDecision> {
    if let Ok(Some(raw)) = db.fact(id, FACT_PREDICTION) {
        if let Ok(pred) = serde_json::from_str::<RouteDecision>(&raw) {
            return Some(pred);
        }
    }
    let decision = advise_prompt(prompt, None, has_parent, depends_on_count, dir).ok()?;
    if let Ok(encoded) = serde_json::to_string(&decision) {
        let _ = db.set_fact(id, FACT_PREDICTION, &encoded);
    }
    Some(decision)
}

struct TaskRow {
    id: u32,
    state: String,
    prompt: String,
    provider: String,
    model: String,
    effort: String,
    parent: Option<u32>,
    stopped: bool,
    created: i64,
    flag: String,
    depends_on_count: u16,
}

fn parse_needs_count(raw: &str) -> u16 {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 0;
    }
    if let Ok(arr) = serde_json::from_str::<Vec<Value>>(trimmed) {
        return u16::try_from(arr.len()).unwrap_or(u16::MAX);
    }
    u16::try_from(trimmed.split(',').filter(|s| !s.trim().is_empty()).count()).unwrap_or(u16::MAX)
}

fn read_task_row(db: &Board, id: u32) -> Result<TaskRow> {
    let row = db
        .conn()
        .query_row(
            "SELECT id, state, prompt, provider, model, effort, parent, stopped, created, flag, needs FROM tasks WHERE id=?1",
            [id],
            |r| {
                let needs_raw: String = r.get(10)?;
                Ok(TaskRow {
                    id: r.get(0)?,
                    state: r.get(1)?,
                    prompt: r.get(2)?,
                    provider: r.get(3)?,
                    model: r.get(4)?,
                    effort: r.get(5)?,
                    parent: r.get(6)?,
                    stopped: r.get::<_, i64>(7)? != 0,
                    created: r.get(8)?,
                    flag: r.get(9)?,
                    depends_on_count: parse_needs_count(&needs_raw),
                })
            },
        )
        .optional()?
        .with_context(|| format!("Task #{id} not found for LongHoriZen telemetry"))?;
    Ok(row)
}

fn read_active_task_rows(db: &Board) -> Vec<TaskRow> {
    let Ok(mut stmt) = db.conn().prepare(
        "SELECT id, state, prompt, provider, model, effort, parent, stopped, created, flag, needs FROM tasks WHERE state NOT IN ('done', 'queued') ORDER BY id",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| {
        let needs_raw: String = r.get(10)?;
        Ok(TaskRow {
            id: r.get(0)?,
            state: r.get(1)?,
            prompt: r.get(2)?,
            provider: r.get(3)?,
            model: r.get(4)?,
            effort: r.get(5)?,
            parent: r.get(6)?,
            stopped: r.get::<_, i64>(7)? != 0,
            created: r.get(8)?,
            flag: r.get(9)?,
            depends_on_count: parse_needs_count(&needs_raw),
        })
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

fn observe_lifecycle_event(db: &Board, id: u32, event_kind: &str) -> Result<()> {
    let task = read_task_row(db, id)?;
    let dir = horizon_dir();
    let has_parent = task.parent.is_some();
    let depends_on = task.depends_on_count;
    let bucket = classify_bucket_for_prompt(&task.prompt, None, has_parent, &dir)?;
    let shape = horizon_algo::classify_prompt_shape(&task.prompt, has_parent, depends_on);
    let profile = horizon_algo::classify_horizon(&bucket, &shape);
    let pred = read_or_compute_prediction(db, id, &task.prompt, has_parent, depends_on, &dir);
    let traj = read_trajectory_stats(db, id, task.created);

    let episode = TelemetryEpisode {
        schema_version: TELEMETRY_SCHEMA_VERSION,
        event_kind: event_kind.to_string(),
        project_hash: longhorizen_embed::project_hash(&db.project),
        task_id: id,
        recorded_at_secs: now_unix_secs(),
        family: bucket.family,
        operation: bucket.operation,
        complexity: bucket.complexity,
        difficulty: bucket.difficulty,
        role: bucket.role,
        sources: bucket.sources,
        horizon_class: profile.horizon_class,
        queue_strategy: profile.queue_strategy,
        word_bucket: shape.word_bucket,
        has_acceptance_cue: shape.has_acceptance_cue,
        has_parent,
        child_count: traj.child_count,
        distinct_child_providers: traj.distinct_child_providers,
        provider: if task.provider.trim().is_empty() {
            "unknown".to_string()
        } else {
            task.provider
        },
        requested_model: opt_non_empty(&task.model),
        served_model: None,
        effort: opt_non_empty(&task.effort),
        attempts: traj.attempts,
        model_switches: traj.model_switches,
        effort_escalations: traj.effort_escalations,
        provider_switches: traj.provider_switches,
        limit_hits: traj.limit_hits,
        human_interventions: traj.human_interventions,
        turns: traj.turns,
        queue_wait_secs: traj.queue_wait_secs,
        active_secs: traj.active_secs,
        elapsed_secs: (task.created > 0)
            .then(|| now_unix_secs().saturating_sub(task.created as u64)),
        tokens_total: None,
        tokens_fresh: None,
        quota_delta_bps: None,
        checks_passed: traj.checks_passed,
        checks_failed: traj.checks_failed,
        files_changed: None,
        insertions: None,
        deletions: None,
        resolution: task.state,
        verdict: None,
        interrupted: task.stopped,
        checkpoint_turn_budget: profile.checkpoint_turn_budget,
        over_turn_budget: traj.turns >= profile.checkpoint_turn_budget,
        predicted_model: pred.as_ref().and_then(|p| p.recommended_model.clone()),
        predicted_effort: pred.as_ref().and_then(|p| p.recommended_effort.clone()),
        predicted_pass_bps: pred.as_ref().and_then(|p| p.expected_pass_bps),
        predicted_hold_reason: pred.as_ref().and_then(|p| p.hold_reason.clone()),
        matched_recommendation: None,
    };
    append_telemetry_episode(&dir, &db.project, &episode)
}

fn record_settled_telemetry(
    db: &Board,
    id: u32,
    resolution: &str,
    verdict: Option<&str>,
    summary: Option<&EmitSummary>,
    diff_stats: Option<(u32, u64, u64)>,
    dir: &Path,
) -> Result<()> {
    let task = read_task_row(db, id)?;
    let has_parent = task.parent.is_some();
    let depends_on = task.depends_on_count;
    let bucket = classify_bucket_for_prompt(&task.prompt, None, has_parent, dir)?;
    let shape = horizon_algo::classify_prompt_shape(&task.prompt, has_parent, depends_on);
    let profile = horizon_algo::classify_horizon(&bucket, &shape);
    let pred = db
        .fact(id, FACT_PREDICTION)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<RouteDecision>(&raw).ok());
    let traj = read_trajectory_stats(db, id, task.created);

    let runs = db.runs().unwrap_or_default();
    let task_runs: Vec<(&str, &str, u64, u64)> = runs
        .iter()
        .filter(|r| r.task == id && !r.lost)
        .filter_map(|r| Some((r.provider.as_str(), r.dir.as_str(), r.started, r.ended?)))
        .collect();
    let quota_delta_bps = compute_quota_delta_bps(&task_runs);

    let served_model = summary
        .and_then(|s| s.served_model.clone())
        .or_else(|| {
            db.fact(id, "served_model")
                .ok()
                .flatten()
                .and_then(|s| opt_non_empty(&s))
        });
    let req_model_opt = opt_non_empty(&task.model);
    let actual_model = served_model.as_deref().or(req_model_opt.as_deref());
    let actual_effort = opt_non_empty(&task.effort);

    let matched_recommendation = pred.as_ref().and_then(|p| {
        let pm = p.recommended_model.as_deref()?;
        let am = actual_model?;
        let model_eq = pm.eq_ignore_ascii_case(am);
        let effort_eq = match (p.recommended_effort.as_deref(), actual_effort.as_deref()) {
            (Some(pe), Some(ae)) => pe.eq_ignore_ascii_case(ae),
            _ => true,
        };
        Some(model_eq && effort_eq)
    });

    let now_secs = now_unix_secs();
    let episode = TelemetryEpisode {
        schema_version: TELEMETRY_SCHEMA_VERSION,
        event_kind: "task_settled".to_string(),
        project_hash: longhorizen_embed::project_hash(&db.project),
        task_id: id,
        recorded_at_secs: now_secs,
        family: bucket.family,
        operation: bucket.operation,
        complexity: bucket.complexity,
        difficulty: bucket.difficulty,
        role: bucket.role,
        sources: bucket.sources,
        horizon_class: profile.horizon_class,
        queue_strategy: profile.queue_strategy,
        word_bucket: shape.word_bucket,
        has_acceptance_cue: shape.has_acceptance_cue,
        has_parent,
        child_count: traj.child_count,
        distinct_child_providers: traj.distinct_child_providers,
        provider: if task.provider.trim().is_empty() {
            "unknown".to_string()
        } else {
            task.provider
        },
        requested_model: opt_non_empty(&task.model),
        served_model,
        effort: actual_effort,
        attempts: traj.attempts,
        model_switches: traj.model_switches,
        effort_escalations: traj.effort_escalations,
        provider_switches: traj.provider_switches,
        limit_hits: traj.limit_hits,
        human_interventions: traj.human_interventions,
        turns: traj.turns,
        queue_wait_secs: traj.queue_wait_secs,
        active_secs: traj.active_secs,
        elapsed_secs: (task.created > 0).then(|| now_secs.saturating_sub(task.created as u64)),
        tokens_total: summary.and_then(|s| s.tokens_measured),
        tokens_fresh: summary.and_then(|s| s.fresh_tokens_measured),
        quota_delta_bps,
        checks_passed: traj.checks_passed,
        checks_failed: traj.checks_failed,
        files_changed: diff_stats.map(|d| d.0),
        insertions: diff_stats.map(|d| d.1),
        deletions: diff_stats.map(|d| d.2),
        resolution: resolution.to_string(),
        verdict: verdict.map(ToString::to_string),
        interrupted: task.stopped,
        checkpoint_turn_budget: profile.checkpoint_turn_budget,
        over_turn_budget: traj.turns >= profile.checkpoint_turn_budget,
        predicted_model: pred.as_ref().and_then(|p| p.recommended_model.clone()),
        predicted_effort: pred.as_ref().and_then(|p| p.recommended_effort.clone()),
        predicted_pass_bps: pred.as_ref().and_then(|p| p.expected_pass_bps),
        predicted_hold_reason: pred.as_ref().and_then(|p| p.hold_reason.clone()),
        matched_recommendation,
    };
    append_telemetry_episode(dir, &db.project, &episode)
}

fn evaluate_board_controls(db: &Board) -> Vec<ControlDirective> {
    let tasks = read_active_task_rows(db);
    let dir = horizon_dir();
    let mut out = Vec::new();
    for task in tasks {
        let has_parent = task.parent.is_some();
        let depends_on = task.depends_on_count;
        let (horizon_class, checkpoint_turn_budget) = if let Ok(Some(raw)) =
            db.fact(task.id, FACT_PREDICTION)
        {
            if let Ok(pred) = serde_json::from_str::<RouteDecision>(&raw) {
                (pred.horizon_class, pred.checkpoint_turn_budget)
            } else {
                (HorizonClass::BoundedMulti, horizon_algo::LONG_TAIL_TURN_THRESHOLD)
            }
        } else {
            let bucket = classify_bucket_for_prompt(&task.prompt, None, has_parent, &dir)
                .unwrap_or_else(|_| BucketSpec {
                    family: "general".to_string(),
                    operation: "transform".to_string(),
                    complexity: 2,
                    difficulty: 2,
                    role: if has_parent { "delegated" } else { "standalone" }.to_string(),
                    sources: "single".to_string(),
                });
            let shape = horizon_algo::classify_prompt_shape(&task.prompt, has_parent, depends_on);
            let prof = horizon_algo::classify_horizon(&bucket, &shape);
            (prof.horizon_class, prof.checkpoint_turn_budget)
        };
        let traj = read_trajectory_stats(db, task.id, task.created);
        let metrics = ActiveTaskMetrics {
            task_id: task.id,
            state: task.state.clone(),
            horizon_class,
            checkpoint_turn_budget,
            attempts: traj.attempts,
            turns: traj.turns,
            human_interventions: traj.human_interventions,
            checks_failed: traj.checks_failed,
            checks_passed: traj.checks_passed,
            limit_hits: traj.limit_hits,
            currently_limited: task.flag == "limited",
            child_count: traj.child_count,
            active_seconds: traj.active_secs.unwrap_or(0),
        };
        out.push(horizon_algo::evaluate_active_control(&metrics));
    }
    out
}

fn backfill_settled_tasks(db: &Board, dir: &Path) -> Result<Value> {
    let path = telemetry_path(dir, &db.project);
    let already = settled_task_ids_in_file(&path);
    let mut stmt = db
        .conn()
        .prepare("SELECT id, state FROM tasks WHERE state IN ('done', 'failed') ORDER BY id")?;
    let rows: Vec<(u32, String)> = stmt
        .query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))?
        .filter_map(Result::ok)
        .collect();

    let mut captured = 0u64;
    let mut skipped = 0u64;
    let mut errors = 0u64;
    let was_auto = auto_enabled(db);

    for (id, state) in rows {
        if already.contains(&id) {
            skipped = skipped.saturating_add(1);
            continue;
        }
        let resolution = if state == "failed" {
            "cancelled"
        } else {
            let has_finish: bool = db
                .conn()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM events WHERE task=?1 AND kind IN ('finish', 'close'))",
                    [id],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if has_finish { "finished" } else { "done" }
        };

        if was_auto || task_meta(db, id).is_some() {
            match capture_outcome(db, id, resolution, None, None, None) {
                Ok(Some(_)) => captured = captured.saturating_add(1),
                Ok(None) => skipped = skipped.saturating_add(1),
                Err(_) => errors = errors.saturating_add(1),
            }
        } else {
            match record_settled_telemetry(db, id, resolution, None, None, None, dir) {
                Ok(()) => captured = captured.saturating_add(1),
                Err(_) => errors = errors.saturating_add(1),
            }
        }
    }
    Ok(json!({
        "captured": captured,
        "skipped": skipped,
        "errors": errors,
        "telemetry_this_board": count_jsonl_lines(&path),
        "telemetry_episodes": count_all_telemetry_lines(dir),
    }))
}

fn read_anonymized_diff_stats(worktree: &Path) -> Option<(u32, u64, u64)> {
    if !worktree.is_dir() {
        return None;
    }
    let mut cmd = Command::new("git");
    cmd.current_dir(worktree)
        .args(["diff", "--numstat", "HEAD~1..HEAD"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut files = 0u32;
    let mut ins = 0u64;
    let mut del = 0u64;
    for line in text.lines() {
        let mut parts = line.split('\t');
        let Some(a) = parts.next() else { continue };
        let Some(b) = parts.next() else { continue };
        if parts.next().is_none() {
            continue;
        }
        files = files.saturating_add(1);
        if let Ok(n) = a.trim().parse::<u64>() {
            ins = ins.saturating_add(n);
        }
        if let Ok(n) = b.trim().parse::<u64>() {
            del = del.saturating_add(n);
        }
    }
    (files > 0).then_some((files, ins, del))
}
