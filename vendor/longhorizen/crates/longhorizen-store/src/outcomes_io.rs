//! Atomic filesystem helpers and `outcomes/*.json` ingestion matching `hub_io.py`.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use crate::longhorizen_core::canonical_json::digest_value;
use crate::longhorizen_core::ledger::{EventRecord, project_attempts};
use crate::longhorizen_core::normalize::{normalize_model, normalize_setting};
use crate::longhorizen_core::outcome::{
    OutcomeDisposition, PreparedOutcome, RawAdvisory, RawHumanReview, RawLabels, RawOutcomeReceipt,
    compute_late_patch, prepare_card_outcome,
};
use crate::longhorizen_core::types::{MilliSeconds, OutcomeSource, Resolution};
use crate::longhorizen_core::util::{JsonExt, parse_scaled_decimal};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::longhorizen_store::db::{HubDb, ms_to_json_seconds};
use crate::longhorizen_store::util::{read_json_bom, scaled_json_num, write_temp_synced};

const CARD_HOLDS: &[&str] = &[
    "incomplete cost or review", "below quality floor", "sparse evidence", "unknown setting",
    "incomplete linked work", "partial objective", "critical error requires review",
    "reopened task requires review", "mixed profiles", "unsupported setting",
    "incomplete class labels", "manual decision", "no matching scope",
];

/// Aggregate counts returned by [`collect_card_outcomes`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectSummary {
    /// Total `.json` files processed.
    pub files: usize,
    /// Newly ingested outcomes awaiting human review.
    pub pending: usize,
    /// Newly ingested outcomes or late reviews recorded.
    pub reviewed: usize,
    /// Existing outcomes enriched with late measurements.
    pub measured: usize,
    /// Existing outcomes with no new data.
    pub unchanged: usize,
    /// Unfinished outcomes skipped (cancelled, interrupted, plain discard).
    pub unfinished: usize,
    /// Files rejected due to schema or validation failure.
    pub invalid: usize,
    /// Files conflicting with an existing task with a different `input_digest`.
    pub conflict: usize,
    /// Optional status message when the outcomes directory is absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

#[derive(Deserialize)]
struct WireOutcome {
    version: u32, source: OutcomeSource, card_id: String, objective: String,
    input_digest: String, project_hash: String, inferred: RawLabels, selected: RawLabels,
    #[serde(default)] advisory: Option<RawAdvisory>, #[serde(default)] provider: Option<String>,
    #[serde(default)] requested_model: Option<String>, #[serde(default)] served_model: Option<String>,
    #[serde(default)] requested_effort: Option<String>, profile: String, resolution: Resolution,
    independent_review_required: bool, #[serde(default)] human_review: Option<RawHumanReview>,
    interrupted: bool, #[serde(default)] tokens_measured: Option<u64>,
    #[serde(default)] fresh_tokens_measured: Option<u64>, resolved_at: String,
    #[serde(default)] active_seconds: Option<Value>, #[serde(default)] active_ms: Option<u64>,
    #[serde(default)] elapsed_seconds: Option<Value>, #[serde(default)] elapsed_ms: Option<u64>,
    #[serde(default)] quota_delta_pct: Option<Value>, #[serde(default)] quota_delta_bps: Option<i32>,
}

/// Atomically writes `bytes` to `path` via a unique temp file and rename with Windows retry loop.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = write_temp_synced(path, bytes)?;
    let mut last_err = None;
    for attempt in 0..8u64 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let retryable = matches!(
                    err.kind(),
                    std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock | std::io::ErrorKind::AlreadyExists
                );
                last_err = Some(err);
                if !retryable || attempt == 7 { break; }
                std::thread::sleep(Duration::from_millis(10u64.saturating_mul(attempt + 1)));
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    match last_err {
        Some(err) => Err(err).with_context(|| format!("failed to replace {}", path.display())),
        None => bail!("failed to replace {}", path.display()),
    }
}

/// Writes `bytes` to `path` only if `path` does not already exist (no-clobber via hard link, falling back to `create_new`).
pub fn write_once(path: &Path, bytes: &[u8]) -> Result<bool> {
    if path.exists() { return Ok(false); }
    let tmp = write_temp_synced(path, bytes)?;
    let link_res = fs::hard_link(&tmp, path);
    let _ = fs::remove_file(&tmp);
    match link_res {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) if matches!(err.kind(), std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied) => {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(path) {
                Ok(mut f) => {
                    if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
                        drop(f);
                        let _ = fs::remove_file(path);
                        return Err(e).with_context(|| format!("failed to write {}", path.display()));
                    }
                    Ok(true)
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                Err(e) => Err(e).with_context(|| format!("failed to create {}", path.display())),
            }
        }
        Err(err) => Err(err).with_context(|| format!("failed to hard-link {}", path.display())),
    }
}

fn value_decimal_str(val: &Value, field: &str) -> Result<String> {
    match val {
        Value::Number(n) => Ok(n.to_string()),
        Value::String(s) => Ok(s.trim().to_string()),
        _ => bail!("{field} must be a number or decimal string"),
    }
}

fn parse_opt_ms(sec: &Option<Value>, ms: Option<u64>, field: &str) -> Result<Option<u64>> {
    match sec.as_ref().filter(|v| !v.is_null()) {
        Some(v) => MilliSeconds::from_seconds_str(&value_decimal_str(v, field)?)
            .map(|m| Some(m.get()))
            .map_err(|e| anyhow!("invalid {field}: {e}")),
        None => Ok(ms),
    }
}

/// Parses an `outcomes/*.json` [`Value`] matching Python `hub_io.py` wire fields into a [`RawOutcomeReceipt`].
pub fn parse_outcome_json_value(value: &Value) -> Result<RawOutcomeReceipt> {
    let w: WireOutcome = serde_json::from_value(value.clone()).context("invalid outcome receipt schema")?;
    let active_ms = parse_opt_ms(&w.active_seconds, w.active_ms, "active_seconds")?;
    let elapsed_ms = parse_opt_ms(&w.elapsed_seconds, w.elapsed_ms, "elapsed_seconds")?;
    let quota_delta_bps = match w.quota_delta_pct.as_ref().filter(|v| !v.is_null()) {
        Some(v) => {
            let scaled = parse_scaled_decimal(&value_decimal_str(v, "quota_delta_pct")?, 2)
                .map_err(|e| anyhow!("invalid quota_delta_pct: {e}"))?;
            Some(i32::try_from(scaled).map_err(|_| anyhow!("quota_delta_bps exceeds i32 range"))?)
        }
        None => w.quota_delta_bps,
    };
    Ok(RawOutcomeReceipt {
        version: w.version, source: w.source, card_id: w.card_id, objective: w.objective,
        input_digest: w.input_digest, project_hash: w.project_hash, inferred: w.inferred,
        selected: w.selected, advisory: w.advisory, provider: w.provider,
        requested_model: w.requested_model, served_model: w.served_model,
        requested_effort: w.requested_effort, profile: w.profile, resolution: w.resolution,
        independent_review_required: w.independent_review_required, human_review: w.human_review,
        interrupted: w.interrupted, tokens_measured: w.tokens_measured,
        fresh_tokens_measured: w.fresh_tokens_measured, quota_delta_bps,
        resolved_at: w.resolved_at, active_ms, elapsed_ms,
    })
}

fn build_start_payload(raw: &RawOutcomeReceipt, prep: &PreparedOutcome) -> Value {
    let adv = raw.advisory.as_ref();
    let advisory_hold = adv.and_then(|a| a.hold_reason.as_deref()).map(|r| if CARD_HOLDS.contains(&r) { r } else { "unknown" });
    let (sug_model, sug_effort) = normalize_setting(
        adv.and_then(|a| a.model.as_deref()).unwrap_or("unknown"),
        adv.and_then(|a| a.effort.as_deref()).unwrap_or("unknown"),
    );
    json!({
        "family": prep.family.as_str(), "operation": prep.operation.as_str(),
        "complexity": prep.complexity.get(), "difficulty": prep.difficulty.get(),
        "role": prep.role.as_str(), "sources": prep.sources.as_str(),
        "task": prep.task_key, "tags": [prep.source.as_str()], "profile": prep.profile,
        "risk": "unknown", "objective": prep.objective_key, "input_digest": prep.input_digest.to_hex(),
        "method": format!("Opt-in {} card", prep.source.display_name()),
        "model": prep.model, "effort": prep.effort,
        "acceptance": "Verify the task result and selected class against the original card.",
        "inferred_family": raw.inferred.family.as_str(), "inferred_operation": raw.inferred.operation.as_str(),
        "inferred_complexity": raw.inferred.complexity, "inferred_difficulty": raw.inferred.difficulty,
        "inferred_role": raw.inferred.role.as_str(), "inferred_sources": raw.inferred.sources.as_str(),
        "class_overridden": raw.selected != raw.inferred, "effort_source": "requested",
        "provider": prep.provider.as_str(),
        "requested_model": normalize_model(raw.requested_model.as_deref().unwrap_or("unknown")),
        "suggested_model": sug_model, "suggested_effort": sug_effort,
        "advisory_hold": advisory_hold, "resolved_at": prep.resolved_at,
    })
}

fn build_submit_payload(prep: &PreparedOutcome, raw_value: &Value) -> Value {
    let seconds_val = raw_value.get("active_seconds").filter(|v| !v.is_null())
        .or_else(|| raw_value.get("elapsed_seconds").filter(|v| !v.is_null()))
        .cloned()
        .or_else(|| prep.duration.map(ms_to_json_seconds))
        .unwrap_or(Value::Null);
    let mut val = json!({
        "result": format!("Review the original card and its checks. Resolution {}", prep.resolution.as_str()),
        "seconds": seconds_val,
        "tokens": prep.usage.map_or(Value::Null, |u| json!(u.total.get())),
    });
    if let Some(m) = val.as_object_mut() {
        if let Some(f) = prep.usage.and_then(|u| u.fresh) { m.insert("fresh".into(), json!(f.get())); }
        if let Some(q) = raw_value.get("quota_delta_pct").filter(|v| !v.is_null()) {
            m.insert("quota_delta_pct".into(), q.clone());
        } else if let Some(bps) = prep.quota_delta_bps {
            m.insert("quota_delta_pct".into(), scaled_json_num(i64::from(bps), 2, true));
        }
    }
    val
}

fn build_late_patch(prior: &[EventRecord], prep: &PreparedOutcome, submit_no_ref: &Value) -> Result<Option<Map<String, Value>>> {
    let attempts = project_attempts(prior).map_err(|e| anyhow!("{e}"))?;
    let Some(cur) = attempts.last() else { return Ok(None); };
    let mut patch = Map::new();
    if let Some(mp) = compute_late_patch(cur, prep) {
        if let Some(t) = mp.tokens { patch.insert("tokens".into(), json!(t.get())); }
        // Enforce `fresh <= existing.tokens` (or newly patched tokens) invariant.
        if let Some(f) = mp.fresh.filter(|f| cur.tokens.or(mp.tokens).is_some_and(|tot| f.get() <= tot.get())) {
            patch.insert("fresh".into(), json!(f.get()));
        }
        if let Some(dur) = mp.duration {
            let sec = submit_no_ref.get("seconds").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| ms_to_json_seconds(dur));
            patch.insert("seconds".into(), sec);
        }
        if let Some(m) = mp.model { patch.insert("model".into(), Value::String(m)); }
        if let Some(e) = mp.effort { patch.insert("effort".into(), Value::String(e)); }
    }
    if !prior.iter().any(|e| e.data.get("quota_delta_pct").is_some_and(|v| !v.is_null())) {
        if let Some(q) = submit_no_ref.get("quota_delta_pct").filter(|v| !v.is_null()) {
            patch.insert("quota_delta_pct".into(), q.clone());
        }
    }
    Ok((!patch.is_empty()).then_some(patch))
}

fn is_same_submission(prior: &[EventRecord], start: &Value, submit_no_ref: &Value) -> (bool, bool) {
    if prior.len() < 2 { return (false, false); }
    let mut submit_with_ref = submit_no_ref.clone();
    if let Some(m) = submit_with_ref.as_object_mut() { m.insert("ref".into(), json!(prior[0].seq.get())); }
    let same = prior[0].data == *start && prior[1].kind == "submit" && prior[1].data == submit_with_ref;
    let same_card = prior[0].kind == "start"
        && prior[1].kind == "submit"
        && prior[0].data.opt_str("input_digest") == start.opt_str("input_digest");
    (same, same_card)
}

fn receipt_file_sig(meta: &fs::Metadata) -> (i64, i64) {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX));
    let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
    (mtime_ns, size)
}

fn ensure_ingested_table(db: &HubDb) -> Result<()> {
    db.conn().execute_batch(
        "CREATE TABLE IF NOT EXISTS ingested_receipts (filename TEXT PRIMARY KEY, mtime_ns INTEGER NOT NULL, size INTEGER NOT NULL);",
    )?;
    Ok(())
}

/// Ingests a single receipt JSON file into `db` under project `"longhorizen"`, bypassing the directory cursor.
pub fn ingest_single_outcome(db: &mut HubDb, receipt_path: &Path) -> Result<CollectSummary> {
    ensure_ingested_table(db)?;
    let mut totals = CollectSummary::default();
    let meta = match fs::symlink_metadata(receipt_path) {
        Ok(m) if !m.file_type().is_symlink() && m.is_file() => m,
        _ => {
            totals.files = 1;
            totals.invalid = 1;
            return Ok(totals);
        }
    };
    let (mtime_ns, size) = receipt_file_sig(&meta);
    let fname = receipt_path.file_name().and_then(|n| n.to_str()).map(str::to_owned);
    ingest_outcome_entries(db, vec![(receipt_path.to_path_buf(), fname, mtime_ns, size)], &mut totals)?;
    Ok(totals)
}

/// Scans `outcomes_dir` for new or modified `*.json` receipts and ingests them into `db` under project `"longhorizen"`.
pub fn collect_card_outcomes(db: &mut HubDb, outcomes_dir: &Path) -> Result<CollectSummary> {
    if !outcomes_dir.is_dir() {
        return Ok(CollectSummary { status: Some("No local Entomatica outcome directory".into()), ..Default::default() });
    }
    ensure_ingested_table(db)?;
    let seen: HashMap<String, (i64, i64)> = {
        let mut stmt = db.conn().prepare_cached("SELECT filename, mtime_ns, size FROM ingested_receipts")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut paths: Vec<PathBuf> = fs::read_dir(outcomes_dir)
        .with_context(|| format!("failed to read {}", outcomes_dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    paths.sort();

    let (mut totals, mut entries) = (CollectSummary::default(), Vec::new());
    for path in paths {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            totals.files = totals.files.saturating_add(1);
            totals.invalid = totals.invalid.saturating_add(1);
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            totals.files = totals.files.saturating_add(1);
            totals.invalid = totals.invalid.saturating_add(1);
            continue;
        }
        let (mtime_ns, size) = receipt_file_sig(&meta);
        let fname = path.file_name().and_then(|n| n.to_str()).map(str::to_owned);
        if mtime_ns > 0 && fname.as_ref().is_some_and(|f| seen.get(f) == Some(&(mtime_ns, size))) {
            totals.files = totals.files.saturating_add(1);
            totals.unchanged = totals.unchanged.saturating_add(1);
            continue;
        }
        entries.push((path, fname, mtime_ns, size));
    }
    if entries.is_empty() { return Ok(totals); }
    ingest_outcome_entries(db, entries, &mut totals)?;
    Ok(totals)
}

fn ingest_outcome_entries(
    db: &mut HubDb,
    entries: Vec<(PathBuf, Option<String>, i64, i64)>,
    totals: &mut CollectSummary,
) -> Result<()> {
    let mut pending_writes = Vec::new();
    let mut cursor_updates: Vec<(String, i64, i64)> = Vec::new();
    for (path, fname, mtime_ns, size) in entries {
        totals.files = totals.files.saturating_add(1);
        let parsed = (|| -> Result<(OutcomeDisposition, RawOutcomeReceipt, Value)> {
            let value = read_json_bom(&path)?;
            let raw = parse_outcome_json_value(&value)?;
            let stem = path.file_stem().and_then(|s| s.to_str()).ok_or_else(|| anyhow!("invalid stem"))?;
            Ok((prepare_card_outcome(&raw, stem).map_err(|e| anyhow!("{e}"))?, raw, value))
        })();
        let (disp, raw, raw_value) = match parsed {
            Ok(v) => v,
            Err(_) => { totals.invalid = totals.invalid.saturating_add(1); continue; }
        };
        let OutcomeDisposition::Ingest(prep) = disp else {
            totals.unfinished = totals.unfinished.saturating_add(1);
            if let Some(f) = fname.filter(|_| mtime_ns > 0) { cursor_updates.push((f, mtime_ns, size)); }
            continue;
        };
        let (start, submit_no_ref) = (build_start_payload(&raw, &prep), build_submit_payload(&prep, &raw_value));
        let prior = db.history("longhorizen", Some(&prep.task_key), None)?;
        if !prior.is_empty() {
            let (same, same_card) = is_same_submission(&prior, &start, &submit_no_ref);
            if !same && !same_card { totals.conflict = totals.conflict.saturating_add(1); continue; }
            let needs_patch = !same && build_late_patch(&prior, &prep, &submit_no_ref)?.is_some();
            let needs_review = prep.human_review.is_some() && !prior.iter().any(|e| e.kind == "review");
            if !needs_patch && !needs_review {
                totals.unchanged = totals.unchanged.saturating_add(1);
                if let Some(f) = fname.filter(|_| mtime_ns > 0) { cursor_updates.push((f, mtime_ns, size)); }
                continue;
            }
        }
        pending_writes.push((*prep, start, submit_no_ref, fname, mtime_ns, size));
    }
    if pending_writes.is_empty() && cursor_updates.is_empty() { return Ok(()); }

    let tx = db.transaction()?;
    for (prep, start, mut submit_no_ref, fname, mtime_ns, size) in pending_writes {
        let (task, actor) = (&prep.task_key, format!("card/{}", prep.card_id));
        let prior = db.history("longhorizen", Some(task), None)?;
        if !prior.is_empty() {
            let (same, same_card) = is_same_submission(&prior, &start, &submit_no_ref);
            if !same && !same_card { totals.conflict = totals.conflict.saturating_add(1); continue; }
            let mut measured = false;
            let late_patch = if same { None } else { build_late_patch(&prior, &prep, &submit_no_ref)? };
            if let Some(mut patch) = late_patch {
                let mkey = format!("{task}/measure/{}", digest_value(&Value::Object(patch.clone())).map_err(|e| anyhow!("{e}"))?.to_hex());
                if !prior.iter().any(|e| e.request == mkey) {
                    let orig_seq = prior[0].seq.get();
                    patch.insert("ref".into(), json!(orig_seq));
                    patch.insert("original".into(), json!(orig_seq));
                    db.append("longhorizen", task, &actor, &mkey, "measurement", &Value::Object(patch))?;
                    measured = true;
                }
            }
            if let Some(hr) = prep.human_review.as_ref().filter(|_| !prior.iter().any(|e| e.kind == "review")) {
                db.record("longhorizen", &hr.reviewer, &format!("{task}/review"), "review", &json!({ "ref": prior[1].seq.get(), "verdict": hr.verdict, "evidence": hr.evidence }))?;
                totals.reviewed = totals.reviewed.saturating_add(1);
            } else if measured {
                totals.measured = totals.measured.saturating_add(1);
            } else {
                totals.unchanged = totals.unchanged.saturating_add(1);
            }
            if let Some(f) = fname.filter(|_| mtime_ns > 0) { cursor_updates.push((f, mtime_ns, size)); }
            continue;
        }
        let start_seq = db.record("longhorizen", &actor, &format!("{task}/start"), "start", &start)?;
        if let Some(m) = submit_no_ref.as_object_mut() { m.insert("ref".into(), json!(start_seq)); }
        let sub_seq = db.record("longhorizen", &actor, &format!("{task}/submit"), "submit", &submit_no_ref)?;
        if let Some(ref hr) = prep.human_review {
            db.record("longhorizen", &hr.reviewer, &format!("{task}/review"), "review", &json!({ "ref": sub_seq, "verdict": hr.verdict, "evidence": hr.evidence }))?;
            totals.reviewed = totals.reviewed.saturating_add(1);
        } else {
            totals.pending = totals.pending.saturating_add(1);
        }
        if let Some(f) = fname.filter(|_| mtime_ns > 0) { cursor_updates.push((f, mtime_ns, size)); }
    }
    if !cursor_updates.is_empty() {
        let mut stmt = tx.conn().prepare_cached(
            "INSERT INTO ingested_receipts(filename, mtime_ns, size) VALUES (?1, ?2, ?3) \
             ON CONFLICT(filename) DO UPDATE SET mtime_ns=excluded.mtime_ns, size=excluded.size",
        )?;
        for (f, m, s) in cursor_updates {
            stmt.execute(rusqlite::params![f, m, s])?;
        }
    }
    tx.commit()?;
    Ok(())
}
