//! Deprecated legacy in-process integration with LongHoriZen (`longhorizen-embed`).
//!
//! Superseded by the Verified-Rust **Ento-zon** v2 native add-on (`entomatica addons`) and opt-in
//! `entomatica measure`. Kept compatible so Finish Pass/Miss grading, `horizon checks`, existing
//! `horizon` / `ento-zon` CLI subcommands, and the shared `~/.longhorizen` store keep working.
//! Never spawns Python, never calls any model/provider automatically, and warns without blocking.

use crate::board::{Board, Run};
use crate::horizon_algo::{
    self, ActiveTaskMetrics, BucketSpec, CandidateEvidence, ControlDirective, ControlSignal,
    HorizonClass, HorizonProfile, PromptShape, ProviderHeadroom, RouteDecision, TelemetryEpisode,
};
use crate::util::cli::{emit, CliArgs};
use crate::util::path::user_home;
use crate::util::proc::git_cmd;
use crate::util::text::{clip_chars, strip_bom};
use crate::util::time::{format_utc_iso, now_u64};
use crate::{history, home, longhorizen_embed, session, usage};
use anyhow::{bail, ensure, Context, Result};
use longhorizen_embed::{
    AdvisorySnapshot, EmitSummary, HorizonAttachment, HumanReviewInput, LocalCheckKind,
    SelectionOverride, TaskOutcomeInput,
};
use rusqlite::{OptionalExtension, Row};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const PREF_AUTO: &str = "horizon.auto";
pub const DEPRECATION_NOTICE: &str = "Note: legacy built-in `entomatica horizon` (alias `ento-zon`) is deprecated in favor of the Ento-zon v2 add-on (`entomatica addons`) and `entomatica measure`. Finish Pass/Miss grading, `horizon checks`, and `~/.longhorizen` remain supported.";
pub const FACT_META: &str = "horizon_meta";
pub const FACT_PREDICTION: &str = "horizon_prediction";
const FACT_SETTLED: &str = "horizon_settled";
/// The size of the task's change, `[files, insertions, deletions]`, kept from before its folder is removed.
const FACT_DIFF: &str = "horizon_diff";
/// The user's grade of the task as it last settled: `pass`, `fail`, or empty for none.
pub const FACT_GRADE: &str = "horizon_grade";
const EV_SETTLED: &str = "task_settled";
const EV_GRADED: &str = "task_graded";
const EV_CHECKED: &str = "task_checked";
/// What the project's own checks on GitHub said of the commit a task was finished at: `passed`, `failed` or `unclear`.
const FACT_REMOTE_CHECKS: &str = "horizon_remote_checks";
/// How long after its Finish a task's result is still looked for.
const REMOTE_CHECKS_SECS: u64 = 14 * 86_400;
pub const LEGACY_PREF_META: &str = "ui.horizon";
const TELEMETRY_SCHEMA_VERSION: u32 = 1;
const TELEMETRY_MAX_BYTES: u64 = 10 * 1024 * 1024;
const ALERTS_CACHE_TTL: Duration = Duration::from_secs(2);
const CATALOG_MAX_AGE_SECS: i64 = 86_400;
const MAX_EVIDENCE_CHARS: usize = 400;
const MAX_QUOTA_DELTA_BPS: i32 = 100_000;
const TASK_COLS: &str = "id, state, prompt, provider, model, effort, account, parent, session, isolated, stopped, created, flag, needs, attempt";

struct TaskRow {
    id: u32, state: String, prompt: String, provider: String, model: String, effort: String,
    account: String, parent: Option<u32>, session: String, isolated: bool, stopped: bool,
    created: i64, flag: String, depends_on_count: u16, attempt: u32,
}

fn row_to_task(r: &Row<'_>) -> rusqlite::Result<TaskRow> {
    let needs_raw: String = r.get(13)?;
    Ok(TaskRow {
        id: r.get(0)?, state: r.get(1)?, prompt: r.get(2)?, provider: r.get(3)?, model: r.get(4)?,
        effort: r.get(5)?, account: r.get(6)?, parent: r.get(7)?, session: r.get(8)?,
        isolated: r.get::<_, i64>(9)? != 0, stopped: r.get::<_, i64>(10)? != 0,
        created: r.get(11)?, flag: r.get(12)?, depends_on_count: parse_needs_count(&needs_raw), attempt: r.get(14)?,
    })
}

fn read_task_row(db: &Board, id: u32) -> Result<TaskRow> {
    db.conn().query_row(&format!("SELECT {TASK_COLS} FROM tasks WHERE id=?1"), [id], row_to_task)
        .optional()?.with_context(|| format!("Task #{id} not found for LongHoriZen"))
}

pub fn horizon_dir() -> PathBuf {
    if let Some(raw) = std::env::var_os("ENTOMATICA_HORIZON_DIR").filter(|v| !v.is_empty()) { return PathBuf::from(raw); }
    user_home().or_else(|| home::user().ok()).unwrap_or_else(|| PathBuf::from(".")).join(".longhorizen")
}

fn is_truthy(raw: &str) -> bool {
    let t = raw.trim();
    t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
}

pub fn auto_enabled(db: &Board) -> bool { db.pref(PREF_AUTO).ok().flatten().is_some_and(|r| is_truthy(&r)) }
pub fn set_auto(db: &Board, on: bool) -> Result<()> {
    if let Some(cache) = ALERTS_CACHE.get() {
        if let Ok(mut g) = cache.lock() { g.remove(&db.project); }
    }
    db.set_pref(PREF_AUTO, if on { "1" } else { "0" })
}

pub fn task_meta(db: &Board, id: u32) -> Option<Value> {
    if let Some(v) = db.fact(id, FACT_META).ok().flatten().and_then(|r| serde_json::from_str::<Value>(&r).ok()).filter(Value::is_object) { return Some(v); }
    let legacy: Value = serde_json::from_str(&db.pref(LEGACY_PREF_META).ok().flatten()?).ok()?;
    let key = id.to_string();
    legacy.get(&key).filter(|v| v.is_object()).cloned()
        .or_else(|| legacy.get("tasks").and_then(|t| t.get(&key)).filter(|v| v.is_object()).cloned())
        .or_else(|| (legacy.get("task_id").and_then(Value::as_u64) == Some(u64::from(id))).then_some(legacy))
}

pub fn set_task_meta(db: &Board, id: u32, val: &Value) -> Result<()> {
    db.set_fact(id, FACT_META, &serde_json::to_string(val).context("Could not serialize horizon metadata")?)
}

pub fn parse_verdict_flags(pass: bool, miss: bool) -> Result<Option<&'static str>> {
    ensure!(!(pass && miss), "Use either --pass or --miss, not both");
    Ok(if pass { Some("pass") } else if miss { Some("fail") } else { None })
}

type FileStamp = (SystemTime, u64);
fn file_stamp(path: &Path) -> Option<FileStamp> { let m = fs::metadata(path).ok()?; Some((m.modified().ok()?, m.len())) }
pub fn feed_stamp(db: &Board) -> (Option<FileStamp>, Option<FileStamp>) {
    if !auto_enabled(db) { return (None, None); }
    let dir = horizon_dir();
    (file_stamp(&dir.join("catalog-v1.json")), file_stamp(&telemetry_path(&dir, &db.project)))
}
pub fn badge_text(db: &Board) -> Option<&'static str> {
    if auto_enabled(db) { Some("LH:ON") } else { None }
}

#[derive(Clone)]
struct CachedCatalog {
    stamp: (SystemTime, u64),
    ts_secs: Option<i64>,
    val: Arc<Value>,
    through: Option<i64>,
    pending: u64,
    pending_live: u64,
    pending_live_metered: u64,
    buckets_with_advice: usize,
}

type TelemetryStampList = Vec<(PathBuf, SystemTime, u64)>;

struct CachedTelemetryEps {
    stamps: TelemetryStampList,
    episodes: Arc<Vec<TelemetryEpisode>>,
}

static CATALOG_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedCatalog>>> = OnceLock::new();
type LineCountMap = HashMap<PathBuf, (SystemTime, u64, u64)>;
static LINE_COUNT_CACHE: OnceLock<Mutex<LineCountMap>> = OnceLock::new();
static TELEMETRY_EPS_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedTelemetryEps>>> = OnceLock::new();
static ALERTS_CACHE: OnceLock<Mutex<HashMap<PathBuf, (Instant, usize)>>> = OnceLock::new();

fn u64_at(v: &Value, k: &str) -> u64 { v.get(k).and_then(Value::as_u64).unwrap_or(0) }
fn parse_tid(raw: &str, ctx: &str) -> Result<u32> { raw.trim_start_matches('#').parse().with_context(|| ctx.to_owned()) }
fn disabled_status(auto_explicit: bool) -> Value {
    json!({
        "enabled": false, "auto": false, "auto_explicit": auto_explicit,
        "deprecated": true, "replacement": "ento.zon add-on + entomatica measure",
        "algo_policy": horizon_algo::ALGO_POLICY, "through": Value::Null,
        "buckets_with_advice": 0, "pending": 0, "pending_live": 0, "pending_live_metered": 0,
        "catalog_fresh": false, "telemetry_this_board": 0, "telemetry_episodes": 0, "active_alerts": 0,
    })
}

fn cached_catalog(dir: &Path) -> Option<(CachedCatalog, bool)> {
    let path = dir.join("catalog-v1.json");
    let meta = fs::metadata(&path).ok().filter(|m| m.is_file())?;
    let stamp = (meta.modified().ok()?, meta.len());
    let now_i = now_u64() as i64;
    let is_fresh = |c: &CachedCatalog| {
        c.val.get("version").and_then(Value::as_u64) == Some(1)
            && c.ts_secs.and_then(|t| now_i.checked_sub(t)).is_some_and(|age| (0..CATALOG_MAX_AGE_SECS).contains(&age))
    };
    let cache = CATALOG_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().ok().and_then(|g| g.get(&path).filter(|c| c.stamp == stamp).cloned()) {
        return Some((hit.clone(), is_fresh(&hit)));
    }
    let val: Value = serde_json::from_str(strip_bom(&fs::read_to_string(&path).ok()?)).ok()?;
    let modified_secs = stamp.0.duration_since(UNIX_EPOCH).ok().and_then(|d| i64::try_from(d.as_secs()).ok());
    let ts_secs = val.get("generated").and_then(Value::as_str).and_then(longhorizen_embed::parse_rfc3339_epoch).or(modified_secs);
    let has_sugg = |x: &Value| x.get("suggestion").is_some_and(Value::is_object);
    let buckets_with_advice = val.get("buckets").and_then(Value::as_object).map_or(0, |bs| {
        bs.values().filter(|b| has_sugg(b) || b.get("scopes").and_then(Value::as_object).is_some_and(|sc| sc.values().any(has_sugg))).count()
    });
    let entry = CachedCatalog {
        stamp, ts_secs, through: val.get("through").and_then(Value::as_i64),
        pending: u64_at(&val, "pending"), pending_live: u64_at(&val, "pending_live"),
        pending_live_metered: u64_at(&val, "pending_live_metered"), buckets_with_advice, val: Arc::new(val),
    };
    let fresh = is_fresh(&entry);
    if let Ok(mut g) = cache.lock() { if g.len() > 16 { g.clear(); } g.insert(path, entry.clone()); }
    Some((entry, fresh))
}

pub fn status_value(db: &Board) -> Value {
    let auto_pref = db.pref(PREF_AUTO).ok().flatten();
    if !auto_pref.as_deref().is_some_and(is_truthy) { return disabled_status(auto_pref.is_some()); }
    let dir = horizon_dir();
    status_value_cached(db, &dir, cached_catalog(&dir).as_ref(), None, None)
}

fn cached_active_alerts(db: &Board) -> usize {
    let cache = ALERTS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(cnt) = cache.lock().ok().and_then(|g| g.get(&db.project).filter(|(at, _)| at.elapsed() < ALERTS_CACHE_TTL).map(|&(_, c)| c)) { return cnt; }
    let cnt = evaluate_board_controls(db).iter().filter(|d| d.signal != ControlSignal::Nominal).count();
    if let Ok(mut g) = cache.lock() { if g.len() > 64 { g.clear(); } g.insert(db.project.clone(), (Instant::now(), cnt)); }
    cnt
}

fn status_value_cached(
    db: &Board, dir: &Path, catalog: Option<&(CachedCatalog, bool)>,
    precomputed_counts: Option<(u64, u64)>, precomputed_controls: Option<&[ControlDirective]>,
) -> Value {
    let auto_pref = db.pref(PREF_AUTO).ok().flatten();
    if !auto_pref.as_deref().is_some_and(is_truthy) { return disabled_status(auto_pref.is_some()); }
    let (catalog_fresh, pending) = catalog.map_or((false, 0), |(c, f)| (*f, c.pending));
    let (through, buckets_with_advice, pending_live, pending_live_metered) = match catalog {
        Some((c, true)) => (c.through, c.buckets_with_advice, c.pending_live, c.pending_live_metered),
        _ => (None, 0, 0, 0),
    };
    let (telemetry_this_board, telemetry_episodes) = precomputed_counts.unwrap_or_else(|| {
        let this_path = telemetry_path(dir, &db.project);
        let this = count_jsonl_lines(&this_path);
        (this, this.saturating_add(count_other_telemetry_lines(dir, &this_path)))
    });
    let active_alerts = precomputed_controls.map_or_else(|| cached_active_alerts(db), |list| list.iter().filter(|d| d.signal != ControlSignal::Nominal).count());
    json!({
        "enabled": true, "auto": true, "auto_explicit": auto_pref.is_some(), "grading": true,
        "deprecated": true, "replacement": "ento.zon add-on + entomatica measure",
        "algo_policy": horizon_algo::ALGO_POLICY, "through": through,
        "buckets_with_advice": buckets_with_advice, "pending": pending,
        "pending_live": pending_live, "pending_live_metered": pending_live_metered,
        "catalog_fresh": catalog_fresh, "telemetry_this_board": telemetry_this_board, "telemetry_episodes": telemetry_episodes, "active_alerts": active_alerts,
    })
}

fn read_catalog_json(dir: &Path) -> Option<Arc<Value>> { cached_catalog(dir).map(|(c, _)| c.val) }

pub fn capture_outcome(
    db: &Board, id: u32, resolution: &str, verdict: Option<&str>, evidence: Option<&str>, pre_worktree: Option<&Path>,
) -> Result<Option<EmitSummary>> {
    capture_outcome_inner(db, id, resolution, verdict, evidence, pre_worktree, true, None, None)
}

type HistoryCache = HashMap<(String, String), std::sync::Arc<Vec<history::Line>>>;

#[allow(clippy::too_many_arguments)]
fn capture_outcome_inner(
    db: &Board, id: u32, resolution: &str, verdict: Option<&str>, evidence: Option<&str>,
    pre_worktree: Option<&Path>, refresh_cat: bool,
    hub_db: Option<&mut longhorizen_embed::HubDb>,
    history_cache: Option<&mut HistoryCache>,
) -> Result<Option<EmitSummary>> {
    let auto_pref = db.pref(PREF_AUTO).ok().flatten();
    if auto_pref.as_deref().is_some_and(|r| !is_truthy(r)) { return Ok(None); }
    let meta = task_meta(db, id);
    if meta.is_none() && !auto_pref.as_deref().is_some_and(is_truthy) { return Ok(None); }
    let task = read_task_row(db, id)?;
    let runs = db.runs_for(id).unwrap_or_default();
    let (active_seconds, task_runs) = task_run_stats(&runs, id);
    let quota_delta_bps = compute_quota_delta_bps_cached(&task_runs, history_cache);
    let turns_count = db.turns_count(id).ok().filter(|&n| n > 0);
    let worktree_path = pre_worktree.map(Path::to_path_buf).or_else(|| task.isolated.then(|| session::folder(&db.project, id)).filter(|w| w.is_dir()));
    // Grok's hooks name the session's updates.jsonl; its token totals are in usage.json beside it.
    let usage_source_path = db.fact(id, "transcript.path").ok().flatten().and_then(|s| opt_non_empty(&s)).map(PathBuf::from)
        .map(|p| if task.provider == "grok" { p.with_file_name("usage.json") } else { p }).filter(|p| p.is_file());
    let config_dir = (!task.account.trim().is_empty() && !task.provider.trim().is_empty())
        .then(|| home::account(&task.account, &task.provider).ok().and_then(|a| opt_non_empty(&a.dir)).map(PathBuf::from)).flatten();
    let res_norm = normalize_resolution_name(resolution)?;
    let human_review = verdict.map(|raw_v| {
        let norm = normalize_verdict(raw_v);
        let def_ev = match (res_norm, norm) { ("discarded", "fail") => "discarded: miss", (_, "pass") => "human pass", _ => "human miss" };
        HumanReviewInput {
            verdict: norm.to_string(), reviewer: Some("human/operator".to_string()),
            evidence: clip_chars(evidence.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(def_ev), MAX_EVIDENCE_CHARS),
        }
    });
    let checks_status = match db.fact(id, "checks.state").ok().flatten().as_deref() { Some("passed") => Some("passed".into()), Some("failed") => Some("failed".into()), _ => None };
    let now_secs = now_u64();
    let served_model_fact = db.fact(id, "served_model").ok().flatten().or_else(|| db.fact(id, "model.served").ok().flatten()).and_then(|s| opt_non_empty(&s));
    let diff_stats = if res_norm == "done" && pre_worktree.is_none() && !task.isolated {
        None
    } else {
        worktree_path.as_deref().and_then(read_anonymized_diff_stats)
            .or_else(|| db.fact(id, FACT_DIFF).ok().flatten().and_then(|s| serde_json::from_str(&s).ok()))
    };

    let input = TaskOutcomeInput {
        task_id: id.to_string(), parent_id: task.parent.map(|p| p.to_string()), repo_path: db.project.clone(),
        provider: opt_non_empty(&task.provider).unwrap_or_else(|| "unknown".into()), requested_model: opt_non_empty(&task.model),
        served_model: served_model_fact, requested_effort: opt_non_empty(&task.effort), worktree_path, session_id: opt_non_empty(&task.session),
        config_dir, usage_source_path, prompt: task.prompt.clone(), attachment: meta.and_then(|v| serde_json::from_value::<HorizonAttachment>(v).ok()),
        active_seconds, elapsed_seconds: (task.created > 0).then(|| now_secs.saturating_sub(task.created as u64)), quota_delta_bps, turns_count,
        checks_status, interrupted: cut_short(&task, res_norm, verdict), resolution: serde_json::from_value(Value::String(res_norm.into())).context("Failed to construct horizon resolution")?,
        human_review, created_at: (task.created > 0).then(|| format_utc_iso(task.created)), resolved_at: Some(format_utc_iso(now_secs as i64)),
        profile: None, source: None, db_path: None,
    };
    let dir = horizon_dir();
    let summary = longhorizen_embed::emit_and_ingest_with_db(input, &dir, refresh_cat, hub_db)?;
    if let Err(err) = record_settled_telemetry(db, &task, res_norm, verdict.map(normalize_verdict), Some(&summary), diff_stats, &runs, Some(quota_delta_bps), &dir) {
        eprintln!("LongHoriZen telemetry warning for #{id}: {err:#}");
    }
    Ok(Some(summary))
}

/// Finish stops an open session first, so a stopped task that was finished, merged or graded is whole.
fn cut_short(task: &TaskRow, resolution: &str, verdict: Option<&str>) -> bool {
    task.stopped && verdict.is_none() && !matches!(resolution, "finished" | "merged")
}

/// How a done or failed task ended, from the board's own record.
fn settled_as(db: &Board, id: u32, state: &str) -> &'static str {
    if state == "failed" { return "cancelled"; }
    let fin = db.conn().query_row("SELECT EXISTS(SELECT 1 FROM events WHERE task=?1 AND kind IN ('finish','close'))", [id], |r| r.get(0)).unwrap_or(false);
    if fin { "finished" } else { "done" }
}

/// The user's pass or miss on a task that is already done, or a change of it.
fn grade_task(db: &Board, id: u32, verdict: &str, evidence: Option<&str>) -> Result<()> {
    let task = read_task_row(db, id)?;
    ensure!(task.state == "done", "Task #{id} is not done. Grade it with  --pass  or  --miss  as you finish it, or once it is done");
    ensure!(auto_enabled(db), "Long Horizon capture is off on this board. Turn it on with  entomatica horizon toggle --on");
    let (dir, res) = (horizon_dir(), settled_as(db, id, &task.state));
    let note = clip_chars(evidence.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(if verdict == "pass" { "human pass" } else { "human miss" }), MAX_EVIDENCE_CHARS);
    let code = longhorizen_embed::card_code(longhorizen_embed::SOURCE, &db.project, &id.to_string());
    if longhorizen_embed::grade_card(&dir, &code, verdict, &note)? {
        let settled = read_telemetry_file_counted(&telemetry_path(&dir, &db.project)).0.into_iter().rev().find(|e| e.event_kind == EV_SETTLED && e.task_id == id);
        match settled {
            Some(ep) => append_telemetry_episode(&dir, &db.project, &TelemetryEpisode {
                event_kind: EV_GRADED.into(), recorded_at_secs: now_u64(), verdict: Some(verdict.into()), interrupted: false, ..ep
            })?,
            None => record_settled_telemetry(db, &task, res, Some(verdict), None, None, &db.runs_for(id).unwrap_or_default(), None, &dir)?,
        }
    } else {
        capture_outcome(db, id, res, Some(verdict), Some(&note), None)?;
    }
    db.set_fact(id, FACT_GRADE, verdict)?;
    db.record(id, "grade", verdict)
}

pub fn capture_outcome_warn(db: &Board, id: u32, resolution: &str, verdict: Option<&str>, evidence: Option<&str>, pre_worktree: Option<&Path>) {
    if let Err(err) = capture_outcome(db, id, resolution, verdict, evidence, pre_worktree) { eprintln!("LongHoriZen capture warning for #{id}: {err:#}"); }
}
fn observe_warn(db: &Board, id: u32, event_kind: &str, label: &str) {
    if auto_enabled(db) { if let Err(e) = observe_lifecycle_event(db, id, event_kind) { eprintln!("LongHoriZen passive {label} warning for #{id}: {e:#}"); } }
}
pub fn observe_queued_warn(db: &Board, id: u32) { observe_warn(db, id, "task_queued", "queue"); }
pub fn observe_started_warn(db: &Board, id: u32) { observe_warn(db, id, "task_started", "start"); }
pub fn observe_control_warn(db: &Board, id: u32, event_kind: &str) { observe_warn(db, id, event_kind, "control"); }
pub fn observe_deleted_warn(db: &Board, id: u32) {
    if !auto_enabled(db) { return; }
    if db.fact(id, FACT_SETTLED).ok().flatten().is_some() { return; }
    let dir = horizon_dir();
    let res = read_task_row(db, id).and_then(|task| {
        let runs = db.runs_for(id).unwrap_or_default();
        record_settled_telemetry(db, &task, "cancelled", None, None, None, &runs, None, &dir)
    });
    if let Err(err) = res { eprintln!("LongHoriZen passive delete warning for #{id}: {err:#}"); }
}

fn normalize_resolution_name(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "finished" | "finish" => Ok("finished"), "merged" | "merge" => Ok("merged"), "done" => Ok("done"),
        "cancelled" | "cancel" => Ok("cancelled"), "discarded" | "discard" => Ok("discarded"),
        other => bail!("Unknown horizon resolution {other:?}"),
    }
}
/// Each commit GitHub has finished checking, newest first, and whether every run on it passed.
fn checked_commits(runs: &Value) -> Vec<(String, bool)> {
    let mut by_sha: Vec<(String, Option<bool>, bool)> = Vec::new();
    for run in runs.as_array().into_iter().flatten() {
        let Some(sha) = run["headSha"].as_str().filter(|s| !s.is_empty()) else { continue };
        let at = by_sha.iter().position(|c| c.0 == sha).unwrap_or_else(|| { by_sha.push((sha.to_owned(), None, false)); by_sha.len() - 1 });
        if run["status"] != "completed" { by_sha[at].2 = true; continue; }
        match run["conclusion"].as_str() {
            Some("success") => by_sha[at].1 = Some(by_sha[at].1.unwrap_or(true)),
            Some("failure" | "timed_out" | "startup_failure") => by_sha[at].1 = Some(false),
            _ => {}
        }
    }
    by_sha.into_iter().filter(|c| !c.2).filter_map(|(sha, passed, _)| Some((sha, passed?))).collect()
}

/// A failure counts against a task only when the commit checked before it had passed: otherwise it may be another task's.
fn result_at(commits: &[(String, bool)], sha: &str) -> Option<&'static str> {
    let at = commits.iter().position(|c| c.0.starts_with(sha))?;
    if commits[at].1 { return Some("passed"); }
    Some(if commits.get(at + 1).is_some_and(|before| before.1) { "failed" } else { "unclear" })
}

/// The branch and commit in a finish record, `entomatica/7 into main at 1a2b3c4, and pushed to origin/main`.
fn landed_at(record: &str) -> Option<(&str, &str)> {
    let (onto, rest) = record.split_once(" into ")?.1.split_once(" at ")?;
    let sha = &rest[..rest.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(rest.len())];
    (sha.len() >= 7).then_some((onto, sha))
}

/// Asks GitHub how its checks went for finished tasks that changed something, and keeps each answer once.
/// Asks nothing when no task is waiting for one.
pub fn read_remote_checks(db: &Board) -> Result<Value> {
    read_remote_checks_with(db, 0)
}

/// Same as [`read_remote_checks`], deferring tasks finished less than 60 seconds ago so `finish`
/// does not block on synchronous `gh run list` calls for brand-new commits.
pub(crate) fn read_remote_checks_for_finish(db: &Board) -> Result<Value> {
    read_remote_checks_with(db, 60)
}

fn read_remote_checks_with(db: &Board, min_age_secs: u64) -> Result<Value> {
    let (mut recorded, mut waiting) = (0u32, 0u32);
    if !auto_enabled(db) { return Ok(json!({ "recorded": recorded, "waiting": waiting })); }
    let now = now_u64();
    let since = i64::try_from(now.saturating_sub(REMOTE_CHECKS_SECS)).unwrap_or(0);
    let until = if min_age_secs == 0 {
        i64::MAX
    } else {
        i64::try_from(now.saturating_sub(min_age_secs)).unwrap_or(0)
    };
    let rows: Vec<(u32, String)> = db.conn().prepare(
        "SELECT e.task, e.data FROM events e JOIN tasks t ON t.id=e.task JOIN facts d ON d.task=e.task AND d.key=?1 \
         WHERE t.state='done' AND e.kind='finish' AND e.at>=?2 AND e.at<=?4 AND e.data LIKE '% into % at %' \
         AND NOT EXISTS(SELECT 1 FROM facts f WHERE f.task=e.task AND f.key=?3) ORDER BY e.id",
    )?.query_map(rusqlite::params![FACT_DIFF, since, FACT_REMOTE_CHECKS, until], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut by_branch: BTreeMap<String, BTreeMap<u32, String>> = BTreeMap::new();
    for (id, record) in &rows {
        if let Some((onto, sha)) = landed_at(record) { by_branch.entry(onto.to_owned()).or_default().insert(*id, sha.to_owned()); }
    }
    let dir = horizon_dir();
    for (onto, tasks) in by_branch {
        let remote = git_cmd(&db.project).args(["config", "--get", &format!("branch.{onto}.remote")]).output().ok().filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).filter(|r| !r.is_empty()).unwrap_or_else(|| "origin".into());
        let client = crate::pr::Client::detect(&db.project, &remote, None, crate::pr::Tools::default())?.with_timeout(Duration::from_secs(10));
        let Some(runs) = client.push_runs(&onto)? else { continue };
        let commits = checked_commits(&runs);
        let mut settled_cache: Option<Vec<TelemetryEpisode>> = None;
        for (id, sha) in tasks {
            let Some(result) = result_at(&commits, &sha) else { waiting += 1; continue };
            if result != "unclear" {
                let settled = settled_cache.get_or_insert_with(|| {
                    read_telemetry_file_counted(&telemetry_path(&dir, &db.project)).0
                });
                let Some(ep) = settled.iter().rev().find(|e| e.event_kind == EV_SETTLED && e.task_id == id) else { continue };
                let (ok, bad) = if result == "passed" { (1, 0) } else { (0, 1) };
                append_telemetry_episode(&dir, &db.project, &TelemetryEpisode {
                    event_kind: EV_CHECKED.into(), recorded_at_secs: now_u64(),
                    checks_passed: ep.checks_passed.saturating_add(ok), checks_failed: ep.checks_failed.saturating_add(bad), ..ep.clone()
                })?;
                recorded += 1;
            }
            db.set_fact(id, FACT_REMOTE_CHECKS, result)?;
        }
    }
    Ok(json!({ "recorded": recorded, "waiting": waiting }))
}

fn normalize_verdict(raw: &str) -> &'static str { if matches!(raw.trim().to_ascii_lowercase().as_str(), "pass" | "passed") { "pass" } else { "fail" } }
fn opt_non_empty(s: &str) -> Option<String> { let t = s.trim(); (!t.is_empty()).then(|| t.to_string()) }

type TaskRunSpan<'a> = (&'a str, &'a str, u64, u64);

fn task_run_stats(runs: &[Run], id: u32) -> (Option<u64>, Vec<TaskRunSpan<'_>>) {
    let (mut active_total, mut has_active, mut out) = (0u64, false, Vec::new());
    for r in runs.iter().filter(|r| r.task == id && !r.lost) {
        if let Some(ended) = r.ended {
            active_total = active_total.saturating_add(ended.saturating_sub(r.started));
            has_active = true;
            out.push((r.provider.as_str(), r.dir.as_str(), r.started, ended));
        }
    }
    (has_active.then_some(active_total), out)
}

fn compute_quota_delta_bps_cached(
    runs: &[(&str, &str, u64, u64)],
    mut cache: Option<&mut HistoryCache>,
) -> Option<i32> {
    let (mut total_pts, mut measured) = (0.0_f64, false);
    for &(provider, dir, started, ended) in runs {
        let lines_owned;
        let lines: &[history::Line] = match cache.as_deref_mut() {
            Some(map) => map.entry((provider.to_owned(), dir.to_owned())).or_insert_with(|| history::read(provider, dir)).as_slice(),
            None => { lines_owned = history::read(provider, dir); lines_owned.as_slice() }
        };
        let start = lines.iter().rev().find(|l| l.at <= started && started - l.at <= history::NEAR)
            .or_else(|| lines.iter().find(|l| l.at >= started && l.at - started <= 120));
        let end = lines.iter().find(|l| l.at >= ended && l.at - ended <= history::NEAR);
        let (Some(start), Some(end)) = (start, end) else { continue };
        if !start.email.is_empty() && !end.email.is_empty() && start.email != end.email { continue; }
        let Some(sw) = start.windows.iter().find(|w| history::name(w).eq_ignore_ascii_case("5-hour")).or_else(|| start.windows.first()) else { continue };
        let Some(ew) = end.windows.iter().find(|w| w.minutes == sw.minutes && w.of == sw.of) else { continue };
        let s_used = if sw.resets.is_some_and(|r| r <= started) { 0.0 }
            else if sw.resets.is_some_and(|r| r <= end.at) || ew.used < sw.used { continue } else { sw.used };
        let delta = ew.used - s_used;
        if delta.is_finite() { total_pts += delta; measured = true; }
    }
    if !measured || !total_pts.is_finite() { return None; }
    let scaled = (total_pts * 100.0).round();
    (scaled >= f64::from(-MAX_QUOTA_DELTA_BPS) && scaled <= f64::from(MAX_QUOTA_DELTA_BPS)).then_some(scaled as i32)
}

fn parse_args(args: &[String], valued: &[&str], switches: &[&str]) -> Result<CliArgs> {
    let p = CliArgs::parse(args, valued)?;
    let allowed: Vec<&str> = valued.iter().chain(switches).copied().collect();
    p.reject_unknown(&allowed)?;
    Ok(p)
}
fn req<'a>(p: &'a CliArgs, flag: &str, usage: &str) -> Result<&'a str> { p.opt(flag).with_context(|| format!("Missing {flag}. {usage}")) }
fn read_prompt_flag(p: &CliArgs, usage: &str) -> Result<String> {
    let pf = req(p, "--prompt-file", usage)?;
    fs::read_to_string(pf).with_context(|| format!("Could not read prompt file {pf}"))
}

/// CLI handler for legacy `entomatica horizon <subcommand> ...` (also aliased as `entomatica ento-zon`).
pub fn cli_horizon(db: &mut Board, args: &[String]) -> Result<i32> {
    let Some((sub, rest)) = args.split_first() else {
        bail!("{DEPRECATION_NOTICE}\nLegacy subcommands: horizon status|toggle|preview|advise|control|insights|backfill|checks|grade|queue|local|attach|brief|pending|review|suggest ...");
    };
    if !rest.iter().any(|a| a == "--json") {
        eprintln!("{DEPRECATION_NOTICE}");
    }
    let dir = horizon_dir();
    match sub.as_str() {
        "status" => {
            let p = parse_args(rest, &[], &["--json"])?;
            ensure!(p.positional.is_empty(), "Use horizon status [--json]");
            let v = status_value(db);
            emit(p.has("--json"), &v, || format!("Long Horizon (legacy, deprecated; use Ento-zon v2 add-on + `entomatica measure`): {} (auto={}, fresh={}, through={}, advice_buckets={}, pending={}, pending_live={}, pending_live_metered={})",
                if v["enabled"] == true { "enabled" } else { "off" }, v["auto"], v["catalog_fresh"],
                v["through"].as_i64().map_or_else(|| "none".into(), |n| n.to_string()),
                v["buckets_with_advice"], v["pending"], v["pending_live"], v["pending_live_metered"]))?;
        }
        "toggle" => {
            let p = parse_args(rest, &[], &["--on", "--off", "--json"])?;
            ensure!(p.positional.is_empty(), "Use horizon toggle [--on|--off] [--json]");
            ensure!(!(p.has("--on") && p.has("--off")), "Use either --on or --off, not both");
            let next = if p.has("--on") { true } else if p.has("--off") { false } else { !auto_enabled(db) };
            set_auto(db, next)?;
            emit(p.has("--json"), &status_value(db), || format!("LongHoriZen auto-capture is now {}", if next { "ON" } else { "OFF" }))?;
        }
        "preview" => {
            let p = parse_args(rest, &["--prompt-file", "--selection-json"], &["--json"])?;
            let plan = longhorizen_embed::plan(&read_prompt_flag(&p, "horizon preview --prompt-file PATH [--selection-json JSON] [--json]")?, parse_selection_opt(p.opt("--selection-json"))?, &dir)?;
            emit(p.has("--json"), &plan, || format!("{}\n\n{}\n{}", plan.plan, plan.advisory, plan.question))?;
        }
        "queue" => {
            let p = parse_args(rest, &["--prompt-file", "--question", "--selection-json", "--request-id"], &["--json"])?;
            let prompt = read_prompt_flag(&p, "horizon queue --prompt-file PATH --question TEXT [--selection-json JSON] [--request-id ID] [--json]")?;
            let path = longhorizen_embed::queue_question(&prompt, req(&p, "--question", "horizon queue --prompt-file PATH --question TEXT")?, parse_selection_opt(p.opt("--selection-json"))?, p.opt("--request-id"), &dir)?;
            emit(p.has("--json"), &json!({ "queued": path }), || format!("Queued {}", path.display()))?;
        }
        "local" => {
            let p = parse_args(rest, &["--kind", "--values", "--preview", "--request-id"], &["--json"])?;
            let kind = match req(&p, "--kind", "horizon local --kind remaining|tick --values CSV --preview CSV [--request-id ID] [--json]")?.trim().to_ascii_lowercase().as_str() {
                "remaining" => LocalCheckKind::Remaining, "tick" => LocalCheckKind::Tick, other => bail!("Invalid --kind {other:?}. Use remaining or tick"),
            };
            let path = longhorizen_embed::save_local_check(kind, &parse_i64_csv(req(&p, "--values", "--values CSV required")?, "--values")?, &parse_i64_csv(req(&p, "--preview", "--preview CSV required")?, "--preview")?, p.opt("--request-id"), &dir)?;
            emit(p.has("--json"), &json!({ "saved": path }), || format!("Saved local check {}", path.display()))?;
        }
        "attach" => {
            let p = parse_args(rest, &["--prompt-file", "--raw-json"], &["--json"])?;
            ensure!(p.positional.len() == 1, "Use horizon attach ID --prompt-file PATH --raw-json JSON [--json]");
            let id = parse_tid(&p.positional[0], "Expected numeric task ID")?;
            let _ = db.task(id)?;
            let prompt = read_prompt_flag(&p, "--prompt-file PATH required")?;
            let raw: Value = serde_json::from_str(req(&p, "--raw-json", "--raw-json JSON required")?).context("Invalid --raw-json")?;
            let selected = match raw.get("selected") {
                Some(v) if !v.is_null() => Some(serde_json::from_value::<SelectionOverride>(v.clone()).context("Invalid selected override in --raw-json")?),
                None if raw.get("family").is_some() => Some(serde_json::from_value::<SelectionOverride>(raw.clone()).context("Invalid selection override in --raw-json")?),
                _ => None,
            };
            let advisory = raw.get("advisory").filter(|v| !v.is_null()).and_then(|v| serde_json::from_value::<AdvisorySnapshot>(v.clone()).ok());
            let att = longhorizen_embed::parse_attachment(selected, raw.get("reuse").and_then(Value::as_u64), advisory, &prompt).context("Prompt does not contain a valid [Long Horizon v1] attachment block")?;
            let val = serde_json::to_value(&att)?;
            set_task_meta(db, id, &val)?;
            emit(p.has("--json"), &val, || format!("Attached LongHoriZen metadata to #{id} (digest {})", &att.input_digest[..12.min(att.input_digest.len())]))?;
        }
        "brief" => {
            let p = parse_args(rest, &["--family"], &["--json"])?;
            let val = brief_from_catalog(read_catalog_json(&dir).as_deref(), p.opt("--family").map(|s| s.trim().to_ascii_lowercase()).as_deref());
            emit(p.has("--json"), &val, || {
                let mut out = vec![format!("LongHoriZen brief (through={}, buckets={})", val["through"].as_i64().map_or_else(|| "none".into(), |n| n.to_string()), val["buckets"].as_array().map_or(0, Vec::len))];
                for b in val["buckets"].as_array().into_iter().flatten() {
                    out.push(format!("  {}: {}/{} passed, {} measured", b["bucket"].as_str().unwrap_or(""), b["passes"].as_u64().unwrap_or(0), b["starts"].as_u64().unwrap_or(0), b["measured"].as_u64().unwrap_or(0)));
                }
                out.join("\n")
            })?;
        }
        "pending" => {
            let p = parse_args(rest, &[], &["--live", "--json"])?;
            let items = longhorizen_embed::list_pending(&dir, p.has("--live"))?;
            emit(p.has("--json"), &items, || if items.is_empty() { "No pending submissions awaiting review.".into() } else {
                items.iter().map(|it| format!("seq {}  {}  {}  model={}  tokens={}", it["seq"], it["project"].as_str().unwrap_or(""), it["task"].as_str().unwrap_or(""),
                    it["served_model"].as_str().unwrap_or("unknown"), it["tokens_measured"].as_u64().map_or_else(|| "-".into(), |t| t.to_string()))).collect::<Vec<_>>().join("\n")
            })?;
        }
        "review" => {
            let p = parse_args(rest, &["--evidence"], &["--json"])?;
            ensure!(p.positional.len() == 2, "Use horizon review SEQ pass|fail|environment --evidence TEXT [--json]");
            let seq: i64 = p.positional[0].parse().context("Expected numeric event seq")?;
            let verdict = p.positional[1].trim().to_ascii_lowercase();
            ensure!(matches!(verdict.as_str(), "pass" | "fail" | "environment"), "Invalid verdict {verdict:?}. Use pass, fail, or environment");
            let ev = req(&p, "--evidence", "horizon review SEQ pass|fail|environment --evidence TEXT")?.trim();
            ensure!(!ev.is_empty() && ev.chars().count() <= MAX_EVIDENCE_CHARS, "--evidence must be 1..={MAX_EVIDENCE_CHARS} characters");
            let new_seq = longhorizen_embed::record_review(&dir, seq, &verdict, ev)?;
            emit(p.has("--json"), &json!({ "seq": new_seq, "ref": seq, "verdict": verdict }), || format!("Recorded review seq {new_seq} for submission {seq} ({verdict})"))?;
        }
        "suggest" => {
            let p = parse_args(rest, &["--family", "--complexity", "--difficulty"], &["--json"])?;
            let fam = req(&p, "--family", "horizon suggest --family F --complexity 1-5 --difficulty 1-5 [--json]")?.trim().to_ascii_lowercase();
            let (c, d): (u8, u8) = (req(&p, "--complexity", "--complexity 1-5 required")?.parse().context("Invalid --complexity")?, req(&p, "--difficulty", "--difficulty 1-5 required")?.parse().context("Invalid --difficulty")?);
            ensure!((1..=5).contains(&c) && (1..=5).contains(&d), "complexity and difficulty must be 1..=5");
            let val = read_suggest(&dir, &fam, c, d);
            emit(p.has("--json"), &val, || match val.get("suggestion").and_then(Value::as_object) {
                Some(s) => format!("{fam}/{c}/{d}: {} {} ({}/{} passed)", s.get("model").and_then(Value::as_str).unwrap_or("unknown"), s.get("effort").and_then(Value::as_str).unwrap_or("unknown"), s.get("passed").and_then(Value::as_u64).unwrap_or(0), s.get("starts").and_then(Value::as_u64).unwrap_or(0)),
                None => format!("{fam}/{c}/{d}: no suggestion ({})", val["reason"].as_str().unwrap_or("no matching data")),
            })?;
        }
        "advise" => {
            let p = parse_args(rest, &["--prompt-file", "--task", "--selection-json"], &["--json"])?;
            let (prompt, has_parent, deps) = if let Some(tid) = p.opt("--task") {
                let t = db.task(parse_tid(tid, "Invalid --task ID")?)?;
                (t.prompt, t.parent.is_some(), u16::try_from(t.needs.len()).unwrap_or(u16::MAX))
            } else { (read_prompt_flag(&p, "horizon advise (--prompt-file PATH | --task ID) [--selection-json JSON] [--json]")?, false, 0) };
            let d = advise_prompt(&prompt, parse_selection_opt(p.opt("--selection-json"))?, has_parent, deps, &dir)?;
            emit(p.has("--json"), &d, || {
                let rec = match (&d.recommended_model, &d.recommended_effort) { (Some(m), Some(e)) => format!("{m} ({e})"), _ => format!("hold ({})", d.hold_reason.as_deref().unwrap_or("sparse_evidence")) };
                format!("LongHoriZen advise [{}] {} · horizon={} · queue={} · checkpoint_turns={} · pick={rec}\n  {}", d.policy, d.bucket_key, d.horizon_class.as_str(), d.queue_strategy.as_str(), d.checkpoint_turn_budget, d.rationale)
            })?;
        }
        "control" => {
            let p = parse_args(rest, &[], &["--json"])?;
            ensure!(p.positional.is_empty(), "Use horizon control [--json]");
            let list = evaluate_board_controls(db);
            emit(p.has("--json"), &list, || if list.is_empty() { "No active or review tasks to evaluate.".into() } else {
                list.iter().map(|d| format!("#{} [{}] {} — {}", d.task_id, d.signal.as_str(), d.reason, d.action)).collect::<Vec<_>>().join("\n")
            })?;
        }
        "insights" => {
            let p = parse_args(rest, &[], &["--all-projects", "--json"])?;
            ensure!(p.positional.is_empty(), "Use horizon insights [--all-projects] [--json]");
            let (all, this_path) = (p.has("--all-projects"), telemetry_path(&dir, &db.project));
            let (episodes, this_n, total_n) = if all { read_all_telemetry_counted(&dir, &this_path) } else {
                let (eps, n) = read_telemetry_file_counted(&this_path);
                (eps, n, n.saturating_add(count_other_telemetry_lines(&dir, &this_path)))
            };
            let (catalog, insights, controls) = (cached_catalog(&dir), horizon_algo::compute_insights(&episodes), evaluate_board_controls(db));
            let status = status_value_cached(db, &dir, catalog.as_ref(), Some((this_n, total_n)), Some(&controls));
            let payload = json!({ "scope": if all { "all_projects" } else { "workspace" }, "status": status, "insights": insights, "controls": controls, "catalog": brief_from_catalog(catalog.as_ref().map(|(c, _)| c.val.as_ref()), None) });
            emit(p.has("--json"), &payload, || {
                let mut out = vec![
                    format!("LongHoriZen insights ({}, policy={}): {} settled ({} metered, {} graded: {} pass / {} miss)", if all { "all projects" } else { "this workspace" }, insights.policy, insights.settled_episodes, insights.metered_episodes, insights.verdict_episodes, insights.passes, insights.misses),
                    format!("  Turns: 1-turn={}, 2-3={}, 4+={} (tail share {}.{:02}%)", insights.turn_1_count, insights.turn_2_3_count, insights.turn_4_plus_count, insights.tail_turn_share_bps / 100, insights.tail_turn_share_bps % 100),
                    format!("  Retries: {}.{:02}% · Interventions: {}.{:02}% · Limit hits: {}.{:02}%", insights.retry_rate_bps / 100, insights.retry_rate_bps % 100, insights.intervention_rate_bps / 100, insights.intervention_rate_bps % 100, insights.limit_hit_rate_bps / 100, insights.limit_hit_rate_bps % 100),
                ];
                out.push(format!("  Without a grade: {} with a sign of trouble, {} without. GitHub or local checks: {} passed, {} failed", insights.ungraded_trouble, insights.ungraded_clean, insights.checks_passed, insights.checks_failed));
                for g in &insights.top_evidence_gaps { out.push(format!("  Gap {}: {} ep, {} unreviewed, {} retried — {}", g.bucket_key, g.episodes, g.unreviewed, g.retried, g.next_step)); }
                out.join("\n")
            })?;
        }
        "checks" => {
            let p = parse_args(rest, &[], &["--json"])?;
            ensure!(p.positional.is_empty(), "Use horizon checks [--json]");
            let got = read_remote_checks(db)?;
            emit(p.has("--json"), &got, || format!("Kept GitHub's check result for {} finished task(s). {} still waiting.", got["recorded"], got["waiting"]))?;
        }
        "grade" => {
            const USAGE: &str = "Use horizon grade ID pass|miss [--evidence TEXT] [--json]";
            let p = parse_args(rest, &["--evidence"], &["--json"])?;
            ensure!(p.positional.len() == 2, USAGE);
            let id = parse_tid(&p.positional[0], "Expected numeric task ID")?;
            let word = p.positional[1].trim().to_ascii_lowercase();
            let verdict = match word.as_str() { "pass" => "pass", "miss" | "fail" => "fail", _ => bail!(USAGE) };
            grade_task(db, id, verdict, p.opt("--evidence"))?;
            emit(p.has("--json"), &json!({ "id": id, "grade": verdict }), || format!("Graded #{id}: {}", if verdict == "pass" { "pass" } else { "miss" }))?;
        }
        "backfill" => {
            let p = parse_args(rest, &[], &["--json"])?;
            ensure!(p.positional.is_empty(), "Use horizon backfill [--json]");
            let report = backfill_settled_tasks(db, &dir)?;
            emit(p.has("--json"), &report, || format!("LongHoriZen backfill: captured {} new settled task(s), skipped {} already recorded ({} errors).", report["captured"], report["skipped"], report["errors"]))?;
        }
        other => bail!("Unknown horizon subcommand {other:?}. Use status, toggle, preview, advise, control, insights, backfill, checks, grade, queue, local, attach, brief, pending, review, or suggest\n{DEPRECATION_NOTICE}"),
    }
    Ok(0)
}

fn bucket_row(key: &str, b: &Value) -> Value {
    json!({
        "bucket": key, "starts": u64_at(b, "starts"), "passes": u64_at(b, "passes"),
        "measured": u64_at(b, "measured"), "comparisons": u64_at(b, "comparisons"),
        "suggestion": b.get("suggestion").cloned().unwrap_or(Value::Null),
    })
}

fn brief_from_catalog(cat: Option<&Value>, family_filter: Option<&str>) -> Value {
    let mut rows = Vec::new();
    if let Some(buckets) = cat.and_then(|c| c.get("buckets")).and_then(Value::as_object) {
        let mut keys: Vec<&String> = buckets.keys().collect();
        keys.sort();
        for key in keys {
            if family_filter.is_some_and(|f| !key.split('/').next().unwrap_or("").eq_ignore_ascii_case(f)) { continue; }
            rows.push(bucket_row(key, &buckets[key]));
        }
    }
    json!({ "through": cat.and_then(|c| c.get("through")).cloned().unwrap_or(Value::Null), "buckets": rows })
}

fn read_suggest(dir: &Path, family: &str, complexity: u8, difficulty: u8) -> Value {
    let key = format!("{family}/{complexity}/{difficulty}");
    let Some(cat) = read_catalog_json(dir) else { return json!({ "bucket": key, "suggestion": Value::Null, "reason": "no catalog" }); };
    let through = cat.get("through").cloned().unwrap_or(Value::Null);
    let Some(b) = cat.get("buckets").and_then(Value::as_object).and_then(|m| m.get(&key)) else {
        return json!({ "bucket": key, "through": through, "suggestion": Value::Null, "reason": "no matching bucket" });
    };
    let suggestion = b.get("suggestion").cloned().unwrap_or(Value::Null);
    let reason = if suggestion.is_object() { Value::Null } else { b.get("reason").cloned().unwrap_or_else(|| json!("sparse evidence")) };
    json!({
        "bucket": key, "through": through, "starts": u64_at(b, "starts"),
        "passes": u64_at(b, "passes"), "measured": u64_at(b, "measured"),
        "suggestion": suggestion, "reason": reason,
    })
}

fn parse_selection_opt(raw: Option<&str>) -> Result<Option<SelectionOverride>> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(|s| serde_json::from_str(s).context("Invalid --selection-json payload")).transpose()
}
fn parse_i64_csv(raw: &str, flag: &str) -> Result<Vec<i64>> {
    let t = raw.trim();
    if t.is_empty() { return Ok(Vec::new()); }
    t.split(',').map(|p| p.trim().parse::<i64>().with_context(|| format!("{flag}: invalid integer {:?}", p.trim()))).collect()
}

// ---- Passive telemetry, shadow-mode advisory, live controls & backfill --------------------------

fn telemetry_dir(dir: &Path) -> PathBuf { dir.join("telemetry") }
fn telemetry_path(dir: &Path, project: &Path) -> PathBuf { telemetry_dir(dir).join(format!("{}.jsonl", longhorizen_embed::project_hash(project))) }
fn count_jsonl_lines(path: &Path) -> u64 {
    let Some(stamp) = file_stamp(path) else { return 0 };
    let cache = LINE_COUNT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some(&(m, l, cnt)) = g.get(path) {
            if (m, l) == stamp { return cnt; }
        }
    }
    let cnt = match fs::File::open(path) {
        Ok(mut f) => {
            let mut buf = [0u8; 64 * 1024];
            let (mut lines, mut has_non_ws) = (0u64, false);
            loop {
                let n = match f.read(&mut buf) { Ok(0) | Err(_) => break, Ok(n) => n };
                for &b in &buf[..n] {
                    if b == b'\n' {
                        if has_non_ws { lines += 1; has_non_ws = false; }
                    } else if !b.is_ascii_whitespace() {
                        has_non_ws = true;
                    }
                }
            }
            if has_non_ws { lines += 1; }
            lines
        }
        Err(_) => 0,
    };
    if let Ok(mut g) = cache.lock() {
        if g.len() > 256 { g.clear(); }
        g.insert(path.to_path_buf(), (stamp.0, stamp.1, cnt));
    }
    cnt
}
fn telemetry_jsonl_files(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(telemetry_dir(dir)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl")).collect();
    paths.sort(); paths
}
fn count_other_telemetry_lines(dir: &Path, skip: &Path) -> u64 { telemetry_jsonl_files(dir).into_iter().filter(|p| p != skip).map(|p| count_jsonl_lines(&p)).fold(0u64, u64::saturating_add) }
/// Puts each later grade or check result on the settled record it is about. One whose settled record was rotated
/// away stands in for it, being a full copy.
fn fold_grades(episodes: Vec<TelemetryEpisode>) -> Vec<TelemetryEpisode> {
    let mut out: Vec<TelemetryEpisode> = Vec::with_capacity(episodes.len());
    let mut settled_idx: HashMap<(String, u32), usize> = HashMap::new();
    for mut ep in episodes {
        // Records from before 0.32.3 call work interrupted when Finish itself had stopped the session.
        if ep.event_kind == EV_SETTLED && matches!(ep.resolution.as_str(), "finished" | "merged") { ep.interrupted = false; }
        let checked = ep.event_kind == EV_CHECKED;
        if !checked && ep.event_kind != EV_GRADED {
            if ep.event_kind == EV_SETTLED {
                settled_idx.insert((ep.project_hash.clone(), ep.task_id), out.len());
            }
            out.push(ep);
            continue;
        }
        let key = (ep.project_hash.clone(), ep.task_id);
        match settled_idx.get(&key).copied().and_then(|idx| out.get_mut(idx)) {
            Some(settled) if checked => { settled.checks_passed = ep.checks_passed; settled.checks_failed = ep.checks_failed; }
            Some(settled) => { settled.verdict = ep.verdict; settled.interrupted = false; }
            None => {
                ep.event_kind = EV_SETTLED.into();
                settled_idx.insert(key, out.len());
                out.push(ep);
            }
        }
    }
    out
}
fn read_telemetry_file_counted(path: &Path) -> (Vec<TelemetryEpisode>, u64) {
    let Ok(file) = fs::File::open(path) else { return (Vec::new(), 0) };
    let (mut reader, mut buf, mut out, mut lines) = (BufReader::new(file), Vec::new(), Vec::new(), 0u64);
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let Ok(line) = std::str::from_utf8(&buf) else { continue };
                let t = line.trim();
                if !t.is_empty() { lines += 1; if let Ok(ep) = serde_json::from_str::<TelemetryEpisode>(t) { out.push(ep); } }
            }
        }
    }
    (fold_grades(out), lines)
}
fn read_all_telemetry_counted(dir: &Path, this_path: &Path) -> (Vec<TelemetryEpisode>, u64, u64) {
    let (mut out, mut this_n, mut total_n) = (Vec::new(), 0u64, 0u64);
    for p in telemetry_jsonl_files(dir) {
        let (eps, n) = read_telemetry_file_counted(&p);
        if p == this_path { this_n = n; }
        total_n = total_n.saturating_add(n);
        out.extend(eps);
    }
    (out, this_n, total_n)
}
fn settled_task_ids_in_file(path: &Path) -> HashSet<u32> { read_telemetry_file_counted(path).0.into_iter().filter(|e| e.event_kind == EV_SETTLED).map(|e| e.task_id).collect() }
fn append_telemetry_episode(dir: &Path, project: &Path, episode: &TelemetryEpisode) -> Result<()> {
    crate::util::path::ensure_private_dir(&telemetry_dir(dir))?;
    let path = telemetry_path(dir, project);
    ensure!(!crate::util::path::is_symlink_or_reparse(&path), "Refusing to write symlinked telemetry log {}", path.display());
    if fs::symlink_metadata(&path).map(|m| m.len()).unwrap_or(0) >= TELEMETRY_MAX_BYTES {
        let rotated = path.with_extension("jsonl.1");
        ensure!(!crate::util::path::is_symlink_or_reparse(&rotated), "Refusing to rotate telemetry log over symlink {}", rotated.display());
        let _ = fs::rename(&path, rotated);
    }
    let mut buf = serde_json::to_vec(episode)?;
    buf.push(b'\n');
    let mut file = crate::util::fsx::open_private_options().create(true).append(true).open(path)?;
    file.write_all(&buf)?;
    Ok(())
}

fn cached_settled_episodes(dir: &Path) -> Arc<Vec<TelemetryEpisode>> {
    let files = telemetry_jsonl_files(dir);
    let stamps: TelemetryStampList = files.iter().filter_map(|p| {
        let (m, l) = file_stamp(p)?;
        Some((p.clone(), m, l))
    }).collect();
    let cache = TELEMETRY_EPS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = cache.lock() {
        if let Some(hit) = g.get(dir) {
            if hit.stamps == stamps { return Arc::clone(&hit.episodes); }
        }
    }
    let mut eps = Vec::new();
    for p in &files { eps.extend(read_telemetry_file_counted(p).0.into_iter().filter(|e| e.event_kind == EV_SETTLED && !e.interrupted)); }
    let arc = Arc::new(eps);
    if let Ok(mut g) = cache.lock() {
        if g.len() > 8 { g.clear(); }
        g.insert(dir.to_path_buf(), CachedTelemetryEps { stamps, episodes: Arc::clone(&arc) });
    }
    arc
}

fn classify_bucket_for_prompt(prompt: &str, selection: Option<SelectionOverride>, has_parent: bool, _dir: &Path) -> Result<BucketSpec> {
    let val = serde_json::to_value(longhorizen_embed::classify_bucket(prompt, selection)?)?;
    let str_or = |k: &str, def: &'static str| val.get(k).and_then(Value::as_str).unwrap_or(def);
    let u8_or = |k: &str| val.get(k).and_then(Value::as_u64).and_then(|n| u8::try_from(n).ok()).unwrap_or(2).clamp(1, 5);
    Ok(BucketSpec {
        family: str_or("family", "general").into(), operation: str_or("operation", "transform").into(),
        complexity: u8_or("complexity"), difficulty: u8_or("difficulty"),
        role: match str_or("role", "unknown") { "unknown" => if has_parent { "delegated" } else { "standalone" }, r => r }.into(),
        sources: match str_or("sources", "unknown") { "unknown" => "single", s => s }.into(),
    })
}

fn read_provider_headroom() -> Vec<ProviderHeadroom> {
    let Value::Array(rows) = usage::rows() else { return Vec::new() };
    let (now_secs, mut by_provider) = (now_u64(), BTreeMap::<String, (bool, bool, bool, Option<u8>)>::new());
    for row in rows {
        let Some(provider) = row.get("provider").and_then(Value::as_str).filter(|p| !p.is_empty()) else { continue };
        let avail = !row.get("missing").and_then(Value::as_bool).unwrap_or(false) && row.get("signed_in").and_then(Value::as_bool) != Some(false);
        let (mut min_rem, mut capped): (Option<u8>, bool) = (None, false);
        for w in row.get("windows").and_then(Value::as_array).into_iter().flatten() {
            if w.get("resets").and_then(Value::as_u64).is_some_and(|r| r <= now_secs) { continue; }
            let Some(used) = w.get("used").and_then(Value::as_f64).filter(|u| u.is_finite()) else { continue };
            let rem = (100.0 - used.clamp(0.0, 100.0)).round() as u8;
            if rem == 0 { capped = true; }
            min_rem = Some(min_rem.map_or(rem, |p| p.min(rem)));
        }
        let e = by_provider.entry(provider.to_string()).or_insert((false, true, false, None));
        if avail {
            e.0 = true;
            if !capped { e.1 = false; }
            match min_rem { Some(r) => e.3 = Some(e.3.map_or(r, |b| b.max(r))), None if !capped => e.2 = true, None => {} }
        }
    }
    by_provider.into_iter().map(|(provider, (available, all_capped, unbounded, best_rem))| ProviderHeadroom {
        provider, remaining_pct: if unbounded { None } else { best_rem },
        capped: available && all_capped && !unbounded && best_rem == Some(0), available,
    }).collect()
}

fn candidate_from_catalog_suggestion(s: &Value) -> Option<CandidateEvidence> {
    let o = s.as_object()?;
    let model = o.get("model")?.as_str()?.trim().to_string();
    let effort = o.get("effort").and_then(Value::as_str).unwrap_or("unknown").trim().to_string();
    let rec = |k| o.get("recovery").and_then(|r| r.get(k)).and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 0.0);
    Some(CandidateEvidence {
        provider: horizon_algo::infer_provider_from_model(&model).into(), model, effort,
        starts: o.get("starts").and_then(Value::as_u64).unwrap_or(0), passed: o.get("passed").and_then(Value::as_u64).unwrap_or(0),
        first_call_tokens: o.get("first_call_tokens").and_then(Value::as_u64),
        mean_followup_tokens: o.get("mean_additional_tokens").and_then(Value::as_u64).or_else(|| rec("mean_when_retried").map(|v| v.round() as u64)),
        tokens_per_accept: o.get("tokens_per_accept").and_then(Value::as_u64), intervention_rate_bps: 0,
        retry_rate_bps: rec("retry_rate").map(|v| (v.clamp(0.0, 1.0) * 10_000.0).round() as u32).unwrap_or(0),
        hold: o.get("hold").and_then(Value::as_str).map(ToString::to_string),
    })
}

#[derive(Default)]
struct CandAgg { starts: u64, passed: u64, metered: u64, tokens_sum: u64, accepted_metered: u64, interventions: u64, retried: u64 }
impl CandAgg {
    fn add(&mut self, ep: &TelemetryEpisode, is_pass: bool) {
        self.starts = self.starts.saturating_add(1);
        if is_pass { self.passed = self.passed.saturating_add(1); }
        if ep.human_interventions > 0 { self.interventions = self.interventions.saturating_add(1); }
        if ep.attempts > 1 { self.retried = self.retried.saturating_add(1); }
        if let Some(t) = ep.tokens_total { self.metered += 1; self.tokens_sum = self.tokens_sum.saturating_add(t); if is_pass { self.accepted_metered += 1; } }
    }
    fn into_cand(self, provider: String, model: String, effort: String) -> CandidateEvidence {
        CandidateEvidence {
            provider, model, effort, starts: self.starts, passed: self.passed, mean_followup_tokens: None, hold: None,
            first_call_tokens: (self.metered > 0).then(|| horizon_algo::div_round_u64(self.tokens_sum, self.metered)),
            tokens_per_accept: (self.metered == self.starts && self.accepted_metered > 0).then(|| horizon_algo::div_round_u64(self.tokens_sum, self.accepted_metered)),
            intervention_rate_bps: horizon_algo::ratio_bps(self.interventions, self.starts), retry_rate_bps: horizon_algo::ratio_bps(self.retried, self.starts),
        }
    }
}

fn merge_catalog_candidate(list: &mut Vec<CandidateEvidence>, cat: CandidateEvidence) {
    let same_key = |a: &CandidateEvidence, b: &CandidateEvidence| {
        a.provider.eq_ignore_ascii_case(&b.provider)
            && a.model.eq_ignore_ascii_case(&b.model)
            && a.effort.eq_ignore_ascii_case(&b.effort)
    };
    if let Some(existing) = list.iter_mut().find(|e| same_key(e, &cat)) {
        if cat.starts > existing.starts && (cat.tokens_per_accept.is_some() || existing.tokens_per_accept.is_none()) {
            (existing.starts, existing.passed, existing.first_call_tokens, existing.mean_followup_tokens, existing.tokens_per_accept) =
                (cat.starts, cat.passed, cat.first_call_tokens, cat.mean_followup_tokens, cat.tokens_per_accept);
            existing.retry_rate_bps = existing.retry_rate_bps.max(cat.retry_rate_bps);
            if cat.hold.is_some() { existing.hold = cat.hold; }
        } else if existing.tokens_per_accept.is_none() && cat.tokens_per_accept.is_some() {
            existing.first_call_tokens = existing.first_call_tokens.or(cat.first_call_tokens);
            existing.mean_followup_tokens = existing.mean_followup_tokens.or(cat.mean_followup_tokens);
            existing.tokens_per_accept = cat.tokens_per_accept;
        } else if existing.mean_followup_tokens.is_none() {
            existing.mean_followup_tokens = cat.mean_followup_tokens;
        }
    } else {
        list.push(cat);
    }
}

fn advise_prompt(prompt: &str, selection: Option<SelectionOverride>, has_parent: bool, depends_on_count: u16, dir: &Path) -> Result<RouteDecision> {
    let bucket = classify_bucket_for_prompt(prompt, selection, has_parent, dir)?;
    let shape = horizon_algo::classify_prompt_shape(prompt, has_parent, depends_on_count);
    let mut exact_map: BTreeMap<(String, String, String), CandAgg> = BTreeMap::new();
    let mut fam_map: BTreeMap<(String, String, String), CandAgg> = BTreeMap::new();
    let mut nbr_map: BTreeMap<((u8, u8), String, String, String), CandAgg> = BTreeMap::new();

    for ep in cached_settled_episodes(dir).iter() {
        if ep.family != bucket.family { continue; }
        let dist = ep.complexity.abs_diff(bucket.complexity) + ep.difficulty.abs_diff(bucket.difficulty);
        if dist > 1 { continue; }
        let Some(verdict) = ep.verdict.as_deref().filter(|&v| v == "pass" || v == "fail") else { continue };
        let Some(model) = ep.served_model.as_deref().or(ep.requested_model.as_deref()).filter(|m| !m.is_empty() && *m != "unknown") else { continue };
        let effort = ep.effort.as_deref().filter(|e| !e.is_empty()).unwrap_or("unknown");
        let (is_pass, key) = (verdict == "pass", (ep.provider.clone(), model.to_string(), effort.to_string()));
        if dist == 0 {
            if (ep.operation.as_str(), ep.role.as_str(), ep.sources.as_str()) == (bucket.operation.as_str(), bucket.role.as_str(), bucket.sources.as_str()) {
                exact_map.entry(key.clone()).or_default().add(ep, is_pass);
            }
            fam_map.entry(key).or_default().add(ep, is_pass);
        } else if (1..=5).contains(&ep.complexity) && (1..=5).contains(&ep.difficulty) {
            nbr_map.entry(((ep.complexity, ep.difficulty), key.0, key.1, key.2)).or_default().add(ep, is_pass);
        }
    }

    let mut exact_cands: Vec<CandidateEvidence> = exact_map.into_iter().map(|((p, m, e), a)| a.into_cand(p, m, e)).collect();
    let mut family_cands: Vec<CandidateEvidence> = fam_map.into_iter().map(|((p, m, e), a)| a.into_cand(p, m, e)).collect();
    let mut neighbor_cands: Vec<CandidateEvidence> = nbr_map.into_iter().map(|((_, p, m, e), a)| a.into_cand(p, m, e)).collect();

    if let Some(buckets) = read_catalog_json(dir).and_then(|c| c.get("buckets").and_then(Value::as_object).cloned()) {
        let (bucket_key, scope_key) = (bucket.bucket_key(), bucket.scope_key());
        if let Some(b) = buckets.get(&bucket_key) {
            if let Some(s) = b.get("scopes").and_then(|sc| sc.get(&scope_key)).and_then(|s| s.get("suggestion")).and_then(candidate_from_catalog_suggestion) { merge_catalog_candidate(&mut exact_cands, s); }
            if let Some(s) = b.get("suggestion").and_then(candidate_from_catalog_suggestion) { merge_catalog_candidate(&mut family_cands, s); }
        }
        for nk in horizon_algo::neighbor_bucket_keys(&bucket.family, bucket.complexity, bucket.difficulty) {
            if let Some(s) = buckets.get(&nk).and_then(|b| b.get("suggestion")).and_then(candidate_from_catalog_suggestion) { merge_catalog_candidate(&mut neighbor_cands, s); }
        }
    }
    Ok(horizon_algo::route_task(&bucket, &shape, &exact_cands, &family_cands, &neighbor_cands, &read_provider_headroom()))
}

#[derive(Default)]
struct EventStats { model_switches: u32, effort_escalations: u32, provider_switches: u32, limit_hits: u32, human_interventions: u32, checks_passed: u32, checks_failed: u32 }

fn effort_rank(raw: &str) -> Option<u8> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "minimal" | "low" => Some(1),
        "medium" | "standard" => Some(2),
        "high" => Some(3),
        "xhigh" | "max" | "persistent" => Some(4),
        _ => None,
    }
}

impl EventStats {
    fn record(&mut self, kind: &str, data: &str) {
        match kind {
            "attention" if data == "asked" => self.human_interventions = self.human_interventions.saturating_add(1),
            "limit" => self.limit_hits = self.limit_hits.saturating_add(1),
            "checks" => if data == "passed" { self.checks_passed = self.checks_passed.saturating_add(1); } else { self.checks_failed = self.checks_failed.saturating_add(1); },
            "continue" => {
                if let Ok(v) = serde_json::from_str::<Value>(data) {
                    if v.get("mode").and_then(Value::as_str) == Some("switch") {
                        self.provider_switches = self.provider_switches.saturating_add(1);
                    }
                }
            }
            "edit" => {
                if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(data) {
                    if obj.get("model").is_some_and(|x| !x.is_null()) { self.model_switches = self.model_switches.saturating_add(1); }
                    if let Some(eff) = obj.get("effort").filter(|x| !x.is_null()) {
                        let is_esc = match (eff.get("from").and_then(Value::as_str).and_then(effort_rank), eff.get("to").and_then(Value::as_str).and_then(effort_rank)) {
                            (Some(f), Some(t)) => t > f,
                            _ => true,
                        };
                        if is_esc { self.effort_escalations = self.effort_escalations.saturating_add(1); }
                    }
                    if obj.get("provider").is_some_and(|x| !x.is_null()) { self.provider_switches = self.provider_switches.saturating_add(1); }
                }
            }
            _ => {}
        }
    }
}

struct TrajectoryStats { attempts: u32, ev: EventStats, child_count: u32, distinct_child_providers: u32, queue_wait_secs: Option<u64>, active_secs: Option<u64>, turns: u64 }

fn summarize_runs(runs: &[&Run], base_attempts: u32, created: i64, ev: &mut EventStats) -> (u32, Option<u64>, Option<u64>) {
    let (mut first_started, mut active_total, mut has_active, mut run_count): (Option<u64>, u64, bool, u32) = (None, 0, false, 0);
    let mut providers: HashSet<&str> = HashSet::new();
    for r in runs.iter().filter(|r| !r.lost) {
        run_count = run_count.saturating_add(1);
        if !r.provider.is_empty() { providers.insert(r.provider.as_str()); }
        first_started = Some(first_started.map_or(r.started, |p| p.min(r.started)));
        if let Some(ended) = r.ended { active_total = active_total.saturating_add(ended.saturating_sub(r.started)); has_active = true; }
    }
    if providers.len() > 1 { ev.provider_switches = ev.provider_switches.max((providers.len() - 1) as u32); }
    let wait = (created > 0).then(|| first_started.map(|s| s.saturating_sub(created as u64))).flatten();
    (base_attempts.max(run_count), wait, has_active.then_some(active_total))
}

fn read_trajectory_stats(db: &Board, task: &TaskRow, all_runs: &[Run]) -> TrajectoryStats {
    let mut ev = EventStats::default();
    if let Ok(mut stmt) = db.conn().prepare_cached("SELECT kind, data FROM events WHERE task=?1 AND kind IN ('attention','limit','checks','continue','edit') ORDER BY id") {
        if let Ok(rows) = stmt.query_map([task.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            for (kind, data) in rows.flatten() { ev.record(&kind, &data); }
        }
    }
    let task_runs: Vec<&Run> = all_runs.iter().filter(|r| r.task == task.id).collect();
    let (attempts, queue_wait_secs, active_secs) = summarize_runs(&task_runs, task.attempt, task.created, &mut ev);
    let turns = db.turns_count(task.id).unwrap_or(0);
    let (child_count, distinct_child_providers) = db.conn()
        .query_row("SELECT COUNT(*), COUNT(DISTINCT NULLIF(provider,'')) FROM tasks WHERE parent=?1", [task.id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap_or((0, 0));
    TrajectoryStats { attempts, ev, child_count, distinct_child_providers, queue_wait_secs, active_secs, turns }
}

fn read_or_compute_prediction(db: &Board, id: u32, prompt: &str, has_parent: bool, deps: u16, dir: &Path) -> Option<RouteDecision> {
    if let Some(pred) = db.fact(id, FACT_PREDICTION).ok().flatten().and_then(|r| serde_json::from_str::<RouteDecision>(&r).ok()) { return Some(pred); }
    let decision = advise_prompt(prompt, None, has_parent, deps, dir).ok()?;
    if let Ok(enc) = serde_json::to_string(&decision) { let _ = db.set_fact(id, FACT_PREDICTION, &enc); }
    Some(decision)
}

fn parse_needs_count(raw: &str) -> u16 {
    let t = raw.trim();
    if t.is_empty() { return 0; }
    if let Ok(arr) = serde_json::from_str::<Vec<Value>>(t) { return u16::try_from(arr.len()).unwrap_or(u16::MAX); }
    u16::try_from(t.split(',').filter(|s| !s.trim().is_empty()).count()).unwrap_or(u16::MAX)
}

struct SettledExtras<'a> {
    served_model: Option<String>, tokens_total: Option<u64>, tokens_fresh: Option<u64>, quota_delta_bps: Option<i32>,
    diff_stats: Option<(u32, u64, u64)>, resolution: &'a str, verdict: Option<&'a str>, matched_recommendation: Option<bool>,
}

fn sanitize_telemetry_label(raw: &str, max_len: usize) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.len() > max_len { return None; }
    t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/')).then(|| t.to_string())
}

#[allow(clippy::too_many_arguments)]
fn build_episode(
    project: &Path, event_kind: &str, task: &TaskRow, bucket: BucketSpec, shape: &PromptShape,
    profile: &HorizonProfile, traj: &TrajectoryStats, pred: Option<&RouteDecision>, ex: SettledExtras<'_>,
) -> TelemetryEpisode {
    let now_secs = now_u64();
    TelemetryEpisode {
        schema_version: TELEMETRY_SCHEMA_VERSION, event_kind: event_kind.into(), project_hash: longhorizen_embed::project_hash(project),
        task_id: task.id, recorded_at_secs: now_secs, family: bucket.family, operation: bucket.operation,
        complexity: bucket.complexity, difficulty: bucket.difficulty, role: bucket.role, sources: bucket.sources,
        horizon_class: profile.horizon_class, queue_strategy: profile.queue_strategy, word_bucket: shape.word_bucket,
        has_acceptance_cue: shape.has_acceptance_cue, has_parent: task.parent.is_some(),
        child_count: traj.child_count, distinct_child_providers: traj.distinct_child_providers,
        provider: sanitize_telemetry_label(&task.provider, 32).unwrap_or_else(|| "unknown".into()),
        requested_model: sanitize_telemetry_label(&task.model, 96),
        served_model: ex.served_model.as_deref().and_then(|s| sanitize_telemetry_label(s, 96)),
        effort: sanitize_telemetry_label(&task.effort, 32),
        attempts: traj.attempts, model_switches: traj.ev.model_switches, effort_escalations: traj.ev.effort_escalations,
        provider_switches: traj.ev.provider_switches, limit_hits: traj.ev.limit_hits, human_interventions: traj.ev.human_interventions,
        turns: traj.turns, queue_wait_secs: traj.queue_wait_secs, active_secs: traj.active_secs,
        elapsed_secs: (task.created > 0).then(|| now_secs.saturating_sub(task.created as u64)),
        tokens_total: ex.tokens_total, tokens_fresh: ex.tokens_fresh, quota_delta_bps: ex.quota_delta_bps,
        checks_passed: traj.ev.checks_passed, checks_failed: traj.ev.checks_failed,
        files_changed: ex.diff_stats.map(|d| d.0), insertions: ex.diff_stats.map(|d| d.1), deletions: ex.diff_stats.map(|d| d.2),
        resolution: ex.resolution.into(), verdict: ex.verdict.map(ToString::to_string), interrupted: cut_short(task, ex.resolution, ex.verdict),
        checkpoint_turn_budget: profile.checkpoint_turn_budget, over_turn_budget: traj.turns >= profile.checkpoint_turn_budget,
        predicted_model: pred.and_then(|p| p.recommended_model.clone()), predicted_effort: pred.and_then(|p| p.recommended_effort.clone()),
        predicted_pass_bps: pred.and_then(|p| p.expected_pass_bps), predicted_hold_reason: pred.and_then(|p| p.hold_reason.clone()),
        matched_recommendation: ex.matched_recommendation,
    }
}

fn task_horizon_context(
    db: &Board, task: &TaskRow, dir: &Path, all_runs: &[Run], compute_pred: bool,
) -> Result<(BucketSpec, PromptShape, HorizonProfile, Option<RouteDecision>, TrajectoryStats)> {
    let has_parent = task.parent.is_some();
    let bucket = classify_bucket_for_prompt(&task.prompt, None, has_parent, dir)?;
    let shape = horizon_algo::classify_prompt_shape(&task.prompt, has_parent, task.depends_on_count);
    let profile = horizon_algo::classify_horizon(&bucket, &shape);
    let pred = if compute_pred {
        read_or_compute_prediction(db, task.id, &task.prompt, has_parent, task.depends_on_count, dir)
    } else {
        db.fact(task.id, FACT_PREDICTION).ok().flatten().and_then(|r| serde_json::from_str::<RouteDecision>(&r).ok())
    };
    let traj = read_trajectory_stats(db, task, all_runs);
    Ok((bucket, shape, profile, pred, traj))
}

fn observe_lifecycle_event(db: &Board, id: u32, event_kind: &str) -> Result<()> {
    let (task, dir, runs) = (read_task_row(db, id)?, horizon_dir(), db.runs_for(id).unwrap_or_default());
    let (bucket, shape, profile, pred, traj) = task_horizon_context(db, &task, &dir, &runs, matches!(event_kind, "task_queued" | "task_started"))?;
    let ep = build_episode(&db.project, event_kind, &task, bucket, &shape, &profile, &traj, pred.as_ref(), SettledExtras {
        served_model: None, tokens_total: None, tokens_fresh: None, quota_delta_bps: None,
        diff_stats: None, resolution: &task.state, verdict: None, matched_recommendation: None,
    });
    append_telemetry_episode(&dir, &db.project, &ep)
}

#[allow(clippy::too_many_arguments)]
fn record_settled_telemetry(
    db: &Board, task: &TaskRow, resolution: &str, verdict: Option<&str>, summary: Option<&EmitSummary>,
    diff_stats: Option<(u32, u64, u64)>, all_runs: &[Run], precomputed_quota: Option<Option<i32>>, dir: &Path,
) -> Result<()> {
    let (bucket, shape, profile, pred, traj) = task_horizon_context(db, task, dir, all_runs, false)?;
    let quota_delta_bps = precomputed_quota.unwrap_or_else(|| compute_quota_delta_bps_cached(&task_run_stats(all_runs, task.id).1, None));
    let served_model = summary.and_then(|s| s.served_model.clone()).or_else(|| db.fact(task.id, "served_model").ok().flatten().and_then(|s| opt_non_empty(&s)));
    let (req_model, actual_effort) = (opt_non_empty(&task.model), opt_non_empty(&task.effort));
    let actual_model = served_model.as_deref().or(req_model.as_deref());
    let matched_recommendation = pred.as_ref().and_then(|p| {
        let model_eq = p.recommended_model.as_deref()?.eq_ignore_ascii_case(actual_model?);
        let effort_eq = match (p.recommended_effort.as_deref(), actual_effort.as_deref()) { (Some(pe), Some(ae)) => pe.eq_ignore_ascii_case(ae), _ => true };
        Some(model_eq && effort_eq)
    });
    let ep = build_episode(&db.project, EV_SETTLED, task, bucket, &shape, &profile, &traj, pred.as_ref(), SettledExtras {
        served_model, tokens_total: summary.and_then(|s| s.tokens_measured), tokens_fresh: summary.and_then(|s| s.fresh_tokens_measured),
        quota_delta_bps, diff_stats, resolution, verdict, matched_recommendation,
    });
    append_telemetry_episode(dir, &db.project, &ep)?;
    let _ = db.set_fact(task.id, FACT_SETTLED, "1");
    let _ = db.set_fact(task.id, FACT_GRADE, verdict.unwrap_or_default());
    Ok(())
}

fn evaluate_board_controls(db: &Board) -> Vec<ControlDirective> {
    let conn = db.conn();
    let sql = format!(
        "SELECT {TASK_COLS}, \
         (SELECT COUNT(*) FROM turns tu WHERE tu.task=t.id), \
         (SELECT COUNT(*) FROM tasks ch WHERE ch.parent=t.id), \
         (SELECT f.value FROM facts f WHERE f.task=t.id AND f.key=?1) \
         FROM tasks t WHERE t.state NOT IN ('done','queued') ORDER BY t.id"
    );
    let rows: Vec<(TaskRow, u64, u32, Option<String>)> = match conn.prepare_cached(&sql) {
        Ok(mut stmt) => stmt.query_map([FACT_PREDICTION], |r| {
            Ok((row_to_task(r)?, r.get::<_, u64>(15)?, r.get::<_, u32>(16)?, r.get::<_, Option<String>>(17)?))
        }).map(|rs| rs.flatten().collect()).unwrap_or_default(),
        Err(_) => return Vec::new(),
    };
    if rows.is_empty() { return Vec::new(); }
    let dir = horizon_dir();
    let all_runs = db.runs_active().unwrap_or_default();
    let mut runs_by_task: HashMap<u32, Vec<&Run>> = HashMap::new();
    for r in &all_runs { runs_by_task.entry(r.task).or_default().push(r); }
    let mut events_by_task: HashMap<u32, EventStats> = HashMap::new();
    if let Ok(mut st) = conn.prepare_cached("SELECT e.task,e.kind,e.data FROM events e JOIN tasks t ON t.id=e.task WHERE t.state NOT IN ('done','queued') AND e.kind IN ('attention','limit','checks','continue','edit') ORDER BY e.id") {
        if let Ok(erows) = st.query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
            for (tid, k, d) in erows.flatten() { events_by_task.entry(tid).or_default().record(&k, &d); }
        }
    }

    rows.into_iter().map(|(task, turns, child_count, pred_raw)| {
        let has_parent = task.parent.is_some();
        let (horizon_class, checkpoint_turn_budget) = match pred_raw {
            Some(ref raw) => match serde_json::from_str::<RouteDecision>(raw) {
                Ok(p) => (p.horizon_class, p.checkpoint_turn_budget),
                Err(_) => (HorizonClass::BoundedMulti, horizon_algo::LONG_TAIL_TURN_THRESHOLD),
            },
            None => {
                let bucket = classify_bucket_for_prompt(&task.prompt, None, has_parent, &dir).unwrap_or_else(|_| BucketSpec {
                    family: "general".into(), operation: "transform".into(), complexity: 2, difficulty: 2,
                    role: if has_parent { "delegated" } else { "standalone" }.into(), sources: "single".into(),
                });
                let prof = horizon_algo::classify_horizon(&bucket, &horizon_algo::classify_prompt_shape(&task.prompt, has_parent, task.depends_on_count));
                (prof.horizon_class, prof.checkpoint_turn_budget)
            }
        };
        let mut ev = events_by_task.remove(&task.id).unwrap_or_default();
        let (attempts, _, active_secs) = summarize_runs(runs_by_task.get(&task.id).map(Vec::as_slice).unwrap_or(&[]), task.attempt, task.created, &mut ev);
        horizon_algo::evaluate_active_control(&ActiveTaskMetrics {
            task_id: task.id, state: task.state, horizon_class, checkpoint_turn_budget, attempts,
            turns, human_interventions: ev.human_interventions,
            checks_failed: ev.checks_failed, checks_passed: ev.checks_passed, limit_hits: ev.limit_hits,
            currently_limited: task.flag == "limited", child_count,
            active_seconds: active_secs.unwrap_or(0),
        })
    }).collect()
}

fn backfill_settled_tasks(db: &Board, dir: &Path) -> Result<Value> {
    let path = telemetry_path(dir, &db.project);
    let already = settled_task_ids_in_file(&path);
    let mut stmt = db.conn().prepare("SELECT id, state FROM tasks WHERE state IN ('done','failed') ORDER BY id")?;
    let rows: Vec<(u32, String)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.filter_map(Result::ok).collect();
    let (mut captured, mut skipped, mut errors) = (0u64, 0u64, 0u64);
    let (was_auto, all_runs) = (auto_enabled(db), db.runs().unwrap_or_default());
    let mut captured_outcomes = false;
    let mut history_cache: HashMap<(String, String), std::sync::Arc<Vec<history::Line>>> = HashMap::new();
    let mut hub_db = longhorizen_embed::HubDb::open(&dir.join("research.sqlite3")).ok();
    for (id, state) in rows {
        if already.contains(&id) { skipped = skipped.saturating_add(1); continue; }
        let res = settled_as(db, id, &state);
        if was_auto || task_meta(db, id).is_some() {
            match capture_outcome_inner(db, id, res, None, None, None, false, hub_db.as_mut(), Some(&mut history_cache)) {
                Ok(Some(_)) => { captured += 1; captured_outcomes = true; }
                Ok(None) => skipped += 1,
                Err(_) => errors += 1,
            }
        } else {
            let quota = compute_quota_delta_bps_cached(&task_run_stats(&all_runs, id).1, Some(&mut history_cache));
            match read_task_row(db, id).and_then(|t| record_settled_telemetry(db, &t, res, None, None, None, &all_runs, Some(quota), dir)) { Ok(()) => captured += 1, Err(_) => errors += 1 }
        }
    }
    if captured_outcomes {
        if let Err(err) = longhorizen_embed::refresh_catalog_now(dir) {
            eprintln!("LongHoriZen catalog refresh warning after backfill: {err:#}");
        }
    }
    let this = count_jsonl_lines(&path);
    Ok(json!({ "captured": captured, "skipped": skipped, "errors": errors, "telemetry_this_board": this, "telemetry_episodes": this.saturating_add(count_other_telemetry_lines(dir, &path)) }))
}

/// Keeps the size of a task's change for its outcome. Call it before the task's folder is removed.
pub fn keep_diff_stats(db: &Board, id: u32, worktree: &Path) {
    if !auto_enabled(db) && task_meta(db, id).is_none() { return; }
    if let Some(stats) = read_anonymized_diff_stats(worktree) { let _ = db.set_fact(id, FACT_DIFF, &json!(stats).to_string()); }
}

fn parse_numstat(bytes: &[u8]) -> Option<(u32, u64, u64)> {
    let (mut seen, mut ins, mut del) = (HashSet::new(), 0u64, 0u64);
    for line in String::from_utf8_lossy(bytes).lines() {
        let mut p = line.split('\t');
        let (Some(a), Some(b), Some(path)) = (p.next(), p.next(), p.next()) else { continue };
        seen.insert(path.to_owned());
        if let Ok(n) = a.trim().parse::<u64>() { ins = ins.saturating_add(n); }
        if let Ok(n) = b.trim().parse::<u64>() { del = del.saturating_add(n); }
    }
    (!seen.is_empty()).then(|| (u32::try_from(seen.len()).unwrap_or(u32::MAX), ins, del))
}

fn read_anonymized_diff_stats(worktree: &Path) -> Option<(u32, u64, u64)> {
    if !worktree.is_dir() { return None; }
    for spec in ["main...HEAD", "master...HEAD"] {
        if let Ok(out) = git_cmd(worktree).args(["diff", "--numstat", spec]).output() {
            if out.status.success() {
                if let Some(stats) = parse_numstat(&out.stdout) { return Some(stats); }
            }
        }
    }
    // The work is in the main branch already, so count the commits that were made on this branch.
    let branch = git_cmd(worktree).args(["symbolic-ref", "HEAD"]).output().ok().filter(|o| o.status.success())?;
    let log = git_cmd(worktree).args(["reflog", "show", "--format=%H %gs", String::from_utf8_lossy(&branch.stdout).trim()]).output().ok().filter(|o| o.status.success())?;
    let log = String::from_utf8_lossy(&log.stdout);
    let commits = commits_made(&log);
    if commits.is_empty() { return None; }
    let out = git_cmd(worktree).args(["show", "--numstat", "--format="]).args(&commits).output().ok().filter(|o| o.status.success())?;
    parse_numstat(&out.stdout)
}

/// The commits a branch's reflog (newest first) says were made on it: no merges or pulls, and an amended commit once.
fn commits_made(reflog: &str) -> Vec<&str> {
    let mut made = Vec::new();
    for line in reflog.lines().rev() {
        let Some((sha, what)) = line.split_once(' ') else { continue };
        if what.starts_with("commit (amend)") { made.pop(); }
        if what.starts_with("commit:") || what.starts_with("commit (amend)") { made.push(sha); }
    }
    made.truncate(200);
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_red_commit_counts_only_after_a_green_one() {
        let run = |sha: &str, status: &str, conclusion: &str| json!({ "headSha": sha, "status": status, "conclusion": conclusion });
        let commits = checked_commits(&json!([
            run("ffff0000", "in_progress", ""), run("eeee0000", "completed", "failure"), run("dddd0000", "completed", "failure"),
            run("dddd0000", "completed", "success"), run("cccc0000", "completed", "cancelled"), run("bbbb0000", "completed", "success"),
        ]));
        let said = ["ffff000", "eeee000", "dddd000", "cccc000", "bbbb000", "aaaa000"].map(|sha| result_at(&commits, sha));
        assert_eq!(said, [None, Some("unclear"), Some("failed"), None, Some("passed"), None]);
        assert_eq!(landed_at("entomatica/7 into main at 1a2b3c4, and pushed to origin/main"), Some(("main", "1a2b3c4")));
        assert_eq!(landed_at("stopped while running the checks"), None);
    }

    #[test]
    fn a_check_result_joins_the_settled_record_and_keeps_its_grade() {
        let ep = |kind: &str| TelemetryEpisode { event_kind: kind.into(), task_id: 7, resolution: "finished".into(), ..Default::default() };
        let folded = fold_grades(vec![
            TelemetryEpisode { interrupted: true, ..ep(EV_SETTLED) },
            TelemetryEpisode { verdict: Some("pass".into()), ..ep(EV_GRADED) },
            TelemetryEpisode { checks_failed: 1, ..ep(EV_CHECKED) },
        ]);
        assert_eq!(folded.len(), 1);
        assert_eq!((folded[0].verdict.as_deref(), folded[0].checks_failed, folded[0].interrupted), (Some("pass"), 1, false));
    }

    #[test]
    fn disabled_status_and_notice_point_to_ento_zon_and_measure() {
        let st = disabled_status(false);
        assert_eq!(st["deprecated"], true);
        assert_eq!(st["replacement"], "ento.zon add-on + entomatica measure");
        assert!(DEPRECATION_NOTICE.contains("Ento-zon v2"));
        assert!(DEPRECATION_NOTICE.contains("entomatica measure"));
        assert!(DEPRECATION_NOTICE.contains("horizon checks"));
    }

    #[cfg(unix)]
    #[test]
    fn append_telemetry_episode_rejects_symlinks_on_log_and_rotation_target() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("horizon");
        let project = tmp.path().join("proj");
        fs::create_dir_all(&project).unwrap();
        crate::util::path::ensure_private_dir(&telemetry_dir(&dir)).unwrap();

        let ep = TelemetryEpisode { event_kind: EV_SETTLED.into(), task_id: 1, resolution: "finished".into(), ..Default::default() };
        let path = telemetry_path(&dir, &project);
        let decoy = tmp.path().join("decoy.jsonl");
        fs::write(&decoy, b"secret\n").unwrap();

        // Reject symlinked primary telemetry log.
        std::os::unix::fs::symlink(&decoy, &path).unwrap();
        assert!(append_telemetry_episode(&dir, &project, &ep).is_err());
        fs::remove_file(&path).unwrap();

        // Reject symlinked .jsonl.1 target during rotation.
        let big = vec![b'x'; TELEMETRY_MAX_BYTES as usize + 16];
        fs::write(&path, &big).unwrap();
        let rotated = path.with_extension("jsonl.1");
        std::os::unix::fs::symlink(&decoy, &rotated).unwrap();
        assert!(append_telemetry_episode(&dir, &project, &ep).is_err());
        assert_eq!(fs::read(&decoy).unwrap(), b"secret\n");
    }

    #[test]
    fn read_telemetry_file_counted_skips_invalid_utf8_lines_and_keeps_reading() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("telemetry.jsonl");
        let ep1 = TelemetryEpisode { event_kind: EV_SETTLED.into(), task_id: 1, resolution: "finished".into(), ..Default::default() };
        let ep2 = TelemetryEpisode { event_kind: EV_SETTLED.into(), task_id: 2, resolution: "finished".into(), ..Default::default() };
        let mut raw = Vec::new();
        raw.extend_from_slice(serde_json::to_string(&ep1).unwrap().as_bytes());
        raw.extend_from_slice(b"\n\xff\xfe\n{not json\n");
        raw.extend_from_slice(serde_json::to_string(&ep2).unwrap().as_bytes());
        raw.push(b'\n');
        fs::write(&path, raw).unwrap();

        let (eps, lines) = read_telemetry_file_counted(&path);
        let ids: Vec<u32> = eps.into_iter().map(|e| e.task_id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(lines, 3);
    }
}
