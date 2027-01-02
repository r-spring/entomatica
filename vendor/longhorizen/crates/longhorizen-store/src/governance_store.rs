//! DB-backed paired experiment registration, promotion gate, chronological backtest,
//! pilot opt-in ledger, forecasts, and outcomes reporting matching `governance.py`
//! and `analytics.py`.

#[cfg(feature = "standalone-hub")]
use std::collections::BTreeMap;
use std::collections::BTreeSet;
#[cfg(feature = "standalone-hub")]
use std::fs::File;
#[cfg(feature = "standalone-hub")]
use std::io::Read;
#[cfg(feature = "standalone-hub")]
use std::path::Path;

use anyhow::{Context, Result, anyhow};
#[cfg(feature = "standalone-hub")]
use anyhow::bail;
#[cfg(feature = "standalone-hub")]
use crate::longhorizen_core::analytics::{RecommendQuery, laplace_fixed3, recommend_with_units};
use crate::longhorizen_core::canonical_json::canonical_py_json;
#[cfg(feature = "standalone-hub")]
use crate::longhorizen_core::canonical_json::digest_value;
use crate::longhorizen_core::governance::{
    self as core_gov, GovernanceAttempt, PilotCheckDecision, PilotPolicy, ReviewAttemptRef,
};
#[cfg(feature = "standalone-hub")]
use crate::longhorizen_core::governance::{CompareSpec, PilotBudget};
use crate::longhorizen_core::ledger::parse_rfc3339_epoch_secs;
#[cfg(feature = "standalone-hub")]
use crate::longhorizen_core::ledger::{Attempt, EventRecord, accepted, first_scored, project_attempts};
#[cfg(feature = "standalone-hub")]
use crate::longhorizen_core::normalize::normalize_family_lossy;
use crate::longhorizen_core::types::{MilliSeconds, POLICY, Sha256Hex};
#[cfg(feature = "standalone-hub")]
use crate::longhorizen_core::types::{
    AttemptState, Cohort, EventSeq, MAX_AGE_SECS, Risk, Role, Sources, Stage, Tokens, Verdict,
};
use crate::longhorizen_core::util::JsonExt;
use rusqlite::{Connection, OptionalExtension, params};
#[cfg(feature = "standalone-hub")]
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
#[cfg(feature = "standalone-hub")]
use sha2::{Digest, Sha256};
#[cfg(feature = "standalone-hub")]
use time::format_description::well_known::Rfc3339;
#[cfg(feature = "standalone-hub")]
use time::{Duration, OffsetDateTime};

#[cfg(feature = "standalone-hub")]
use crate::longhorizen_store::db::HubDb;
use crate::longhorizen_store::db::{RawAttemptMeta, now_rfc3339, project_raw_attempts, query_events};
#[cfg(feature = "standalone-hub")]
use crate::longhorizen_store::db::RawProjector;
use crate::longhorizen_store::util::now_unix_secs;
#[cfg(feature = "standalone-hub")]
use crate::longhorizen_store::util::{read_json_bom, scaled_json_num};

/// Sides of a paired experiment.
pub const SIDES: [&str; 2] = core_gov::SIDES;
/// Minimum complete paired objectives required for the promotion gate.
pub const MIN_PAIRS: usize = 30;
/// Quality noninferiority margin in basis points (`200` = `0.02`).
pub const QUALITY_MARGIN_BPS: i64 = 200;

#[cfg(feature = "standalone-hub")]
const SCOPE_FIELDS: &[&str] = &["family", "complexity", "difficulty", "operation", "role", "sources", "profile"];
const CONTEXT_FIELDS: &[&str] = &["source_count", "contract_version", "harness_version", "tools", "method", "rubric", "reversible"];

const GOVERNANCE_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS policy_history(seq INTEGER PRIMARY KEY, project TEXT, received TEXT, actor TEXT, body TEXT);
CREATE TABLE IF NOT EXISTS forecasts(seq INTEGER PRIMARY KEY, project TEXT, task TEXT, payload TEXT);
CREATE TABLE IF NOT EXISTS queue_runs(seq INTEGER PRIMARY KEY, project TEXT, received TEXT, cutoff INTEGER, pin TEXT, body TEXT);
CREATE INDEX IF NOT EXISTS policy_history_project_seq ON policy_history(project, seq);
CREATE INDEX IF NOT EXISTS forecasts_project_seq ON forecasts(project, seq);
CREATE INDEX IF NOT EXISTS queue_runs_project_seq ON queue_runs(project, seq);
";

/// Parameters for [`claim`].
#[cfg(feature = "standalone-hub")]
#[derive(Debug, Clone)]
pub struct ClaimRequest<'a> {
    #[doc = "Project name."] pub project: &'a str,
    #[doc = "Claiming worker actor identity."] pub actor: &'a str,
    #[doc = "Receipt sequence ID of the `start` event."] pub ref_seq: i64,
    #[doc = "Local path to frozen input file whose SHA-256 is verified."] pub input_file: &'a Path,
    #[doc = "Declared model name."] pub model: &'a str,
    #[doc = "Declared effort tier."] pub effort: &'a str,
    #[doc = "Declared execution profile."] pub profile: &'a str,
}

/// Parameters for [`register_pair`].
#[cfg(feature = "standalone-hub")]
#[derive(Debug, Clone)]
pub struct RegisterPairRequest<'a> {
    #[doc = "Project name."] pub project: &'a str,
    #[doc = "Coordinator actor identity."] pub actor: &'a str,
    #[doc = "Stable idempotency key prefix."] pub key: &'a str,
    #[doc = "Base task payload object."] pub data: &'a Value,
    #[doc = "Series name."] pub series: &'a str,
    #[doc = "Optional distinct candidate `(model, effort)` setting."] pub compare: Option<(&'a str, &'a str)>,
    #[doc = "Optional procedure note receipt seq for context comparison."] pub procedure: Option<i64>,
    #[doc = "Optional checkpoint receipt seq for context comparison."] pub checkpoint: Option<i64>,
    #[doc = "Optional review/correct receipt seq for repair comparison."] pub repair: Option<i64>,
}

/// Parameters for [`pilot_enable`].
#[cfg(feature = "standalone-hub")]
#[derive(Debug, Clone)]
pub struct PilotEnableRequest<'a> {
    #[doc = "Project name."] pub project: &'a str,
    #[doc = "Approving session actor identity."] pub actor: &'a str,
    #[doc = "Optional registered series name."] pub series: Option<&'a str>,
    #[doc = "Optional pairs specification JSON path."] pub path: Option<&'a Path>,
    #[doc = "Expected gate manifest digest."] pub manifest: &'a str,
    #[doc = "Token allowance for the pilot window."] pub allowance: u64,
    #[doc = "Approval reference label."] pub approval: &'a str,
    #[doc = "Sampling percentage (`1..=10`)."] pub percent: u8,
}

/// Parameters for [`pilot_allocate`].
#[cfg(feature = "standalone-hub")]
#[derive(Debug, Clone)]
pub struct PilotAllocateRequest<'a> {
    #[doc = "Project name."] pub project: &'a str,
    #[doc = "Requesting actor identity."] pub actor: &'a str,
    #[doc = "Stable idempotency request key."] pub key: &'a str,
    #[doc = "Candidate task payload object."] pub data: &'a Value,
    #[doc = "Optional current provider capacity percentage (`> 5` required)."] pub capacity_percent: Option<u8>,
}

/// Parameters for [`pilot_retry`].
#[cfg(feature = "standalone-hub")]
#[derive(Debug, Clone)]
pub struct PilotRetryRequest<'a> {
    #[doc = "Project name."] pub project: &'a str,
    #[doc = "Requesting actor identity."] pub actor: &'a str,
    #[doc = "Stable idempotency request key."] pub key: &'a str,
    #[doc = "Retry payload object."] pub data: &'a Value,
    #[doc = "Original attempt's `pilot_version`."] pub original_pilot_version: i64,
    #[doc = "Optional current provider capacity percentage (`> 5` required)."] pub capacity_percent: Option<u8>,
}

/// Forecast ledger row joined with observed production outcome when available.
#[cfg(feature = "standalone-hub")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForecastRow {
    #[doc = "Forecast sequence ID."] pub forecast: i64,
    #[doc = "Task identifier."] pub task: String,
    #[doc = "Stored forecast JSON payload enriched with `actual`, `outcome`, and `matched`."] pub body: Value,
}

/// Ensures `policy_history`, `forecasts`, and `queue_runs` tables exist.
pub fn ensure_governance_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(GOVERNANCE_SCHEMA_SQL).context("failed to initialize governance tables")
}

/// Returns the deterministic runtime stamp for pilot verification.
pub fn default_runtime_stamp() -> String {
    // The stamp identifies the legacy store, independently of the enclosing CLI release.
    Sha256Hex::hash_bytes(format!("longhorizen-store:0.1.0:{POLICY}").as_bytes()).to_hex()
}

fn jget(v: &Value, k: &str) -> Value { v.get(k).cloned().unwrap_or(Value::Null) }

fn val_to_ms(v: &Value) -> Option<u64> {
    if let Some(u) = v.as_u64() { MilliSeconds::from_secs(u).ok().map(MilliSeconds::get) }
    else if let Some(s) = v.as_str() { MilliSeconds::from_seconds_str(s).ok().map(MilliSeconds::get) }
    else if v.is_number() { MilliSeconds::from_seconds_str(&v.to_string()).ok().map(MilliSeconds::get) }
    else { None }
}

fn tags_with_holdout(a: &RawAttemptMeta) -> Vec<String> {
    let mut tags = a.tags();
    if a.is_holdout() && !tags.iter().any(|t| t == "holdout") { tags.push("holdout".into()); }
    tags
}

fn raw_to_gov(a: &RawAttemptMeta) -> GovernanceAttempt {
    let ctx: Map<String, Value> = CONTEXT_FIELDS.iter().filter_map(|&k| a.extra.get(k).map(|v| (k.into(), v.clone()))).collect();
    GovernanceAttempt {
        attempt: a.attempt, task: a.task.clone(), cohort: a.cohort, state: a.state, verdict: a.verdict,
        is_ref: a.extra.contains_key("ref"), series: a.series().map(str::to_owned), side: a.side().map(str::to_owned),
        separate_workers: a.separate_workers, registrar: a.registrar.clone().unwrap_or_default(),
        worker: a.worker.clone(), reviewer: a.reviewer.clone(), released_workers: a.released_workers.clone(),
        claimed: a.claim.is_some(), submitted: a.submission.is_some(),
        objective: a.objective().map(str::to_owned), source_group: a.source_group().map(str::to_owned),
        input_digest: a.input_digest().map(str::to_owned), tags: tags_with_holdout(a), risk: a.risk().into(), family: a.family().into(),
        complexity: a.complexity(), difficulty: a.difficulty(), operation: a.operation().map(str::to_owned),
        role: Some(a.role().into()), sources: Some(a.sources().into()), profile: a.profile().into(),
        model: a.model.clone(), effort: a.effort.clone(), method: a.method().map(str::to_owned),
        reuse: a.reuse().map(|r| r.to_string()), acceptance: a.acceptance().map(str::to_owned),
        context_key: canonical_py_json(&Value::Object(ctx)).ok(),
        started_epoch: parse_rfc3339_epoch_secs(&a.started), tokens: a.tokens, fresh: a.fresh,
        duration_ms: a.seconds_val.as_ref().and_then(val_to_ms),
        review_seconds: a.review_seconds_val.as_ref().and_then(val_to_ms).map(|ms| ms.div_ceil(1_000)),
        critical: a.critical, reopened: a.reopened.unwrap_or(false), defect: a.defect.clone(),
        pilot_version: a.pilot_version().and_then(|v| u64::try_from(v).ok()),
    }
}

#[cfg(feature = "standalone-hub")]
fn raw_to_core_attempt(a: &RawAttemptMeta) -> Option<Attempt> {
    Some(Attempt {
        attempt: EventSeq::new(a.attempt).ok()?, task: a.task.clone(), cohort: a.cohort,
        stage: Stage::Start, state: a.state, family: normalize_family_lossy(a.family()),
        operation: a.operation().map(str::to_owned), complexity: a.complexity(), difficulty: a.difficulty(),
        role: Role::parse_str(a.role()).unwrap_or(Role::Unknown),
        sources: Sources::parse_str(a.sources()).unwrap_or(Sources::Unknown),
        risk: Risk::parse_str(a.risk()).unwrap_or(Risk::Unknown),
        profile: a.profile().into(), model: a.model.clone(), effort: a.effort.clone(),
        objective: a.objective().map(str::to_owned), input_digest: a.input_digest().map(str::to_owned),
        source_group: a.source_group().map(str::to_owned), tags: tags_with_holdout(a), worker: a.worker.clone(),
        reviewer: a.reviewer.clone(), verdict: a.verdict, tokens: a.tokens.map(Tokens::new),
        fresh: a.fresh.map(Tokens::new), duration: a.seconds_val.as_ref().and_then(val_to_ms).map(MilliSeconds::new),
        critical: a.critical.unwrap_or(false), reopened: a.reopened.unwrap_or(false),
        is_call: a.call().is_some(), has_series: a.series().is_some_and(|s| !s.is_empty()),
        resolved_at_epoch: a.extra.opt_str("resolved_at").and_then(parse_rfc3339_epoch_secs),
        reviewed_epoch: a.reviewed_epoch,
        submission: a.submission.and_then(|s| EventSeq::new(s).ok()),
        review: a.review.and_then(|r| EventSeq::new(r).ok()),
    })
}

/// Returns `Some(reason)` if reviewing `target` as `actor` must be held under paired blind rules.
pub(crate) fn review_hold_raw(attempts: &[RawAttemptMeta], target: &RawAttemptMeta, actor: &str) -> Option<&'static str> {
    let refs: Vec<ReviewAttemptRef<'_>> = attempts.iter().map(|a| ReviewAttemptRef {
        task: &a.task, series: a.series(), objective: a.objective(), is_ref: a.extra.contains_key("ref"),
        separate_workers: a.separate_workers, registrar: a.registrar.as_deref(),
        worker: a.worker.as_deref(), released_workers: &a.released_workers, submitted: a.submission.is_some(),
    }).collect();
    core_gov::review_hold_raw(&refs, &target.task, Some(actor))
}

#[cfg(feature = "standalone-hub")]
fn micro_to_bps(micro: i64) -> i64 { if micro >= 0 { (micro + 50) / 100 } else { (micro - 50) / 100 } }

/// Exact integer Wilson-based paired quality interval in basis points (`[-10_000, 10_000]`).
#[cfg(feature = "standalone-hub")]
pub fn quality_bounds_bps(n: u64, wins: u64, losses: u64) -> [i64; 2] {
    core_gov::quality_bounds_bps(n, wins, losses)
}

/// Returns the minimum sample plan matching `governance.py:sample_plan`.
#[cfg(feature = "standalone-hub")]
pub fn sample_plan() -> Value {
    let sp = core_gov::sample_plan();
    let lower_bps = micro_to_bps(sp.all_ties_lower_micro);
    json!({
        "minimum_pairs": sp.minimum_pairs, "minimum_source_groups": sp.minimum_source_groups,
        "quality_margin_bps": sp.quality_margin_bps, "all_ties_lower_at_minimum_bps": lower_bps,
        "all_ties_lower_at_minimum": scaled_json_num(lower_bps, 4, false),
        "all_ties_quality_threshold": sp.all_ties_quality_threshold,
    })
}

#[cfg(feature = "standalone-hub")]
fn file_sha256_hex(path: &Path) -> Result<String> {
    if !path.is_file() { bail!("select the frozen input file"); }
    let (mut file, mut hasher, mut buf) = (File::open(path).with_context(|| format!("failed to open {}", path.display()))?, Sha256::new(), [0u8; 64 * 1024]);
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
    }
    Ok(Sha256Hex::from_bytes(hasher.finalize().into()).to_hex())
}

#[cfg(feature = "standalone-hub")]
fn is_known_label(val: Option<&Value>) -> bool {
    match val { None | Some(Value::Null) => false, Some(Value::String(s)) => !s.is_empty() && s != "unknown", Some(_) => true }
}

/// Claims a registered separate-worker paired assignment after verifying input SHA-256.
#[cfg(feature = "standalone-hub")]
pub fn claim(db: &mut HubDb, req: &ClaimRequest<'_>) -> Result<Value> {
    let actual = file_sha256_hex(req.input_file)?;
    let tx = db.transaction()?;
    let start = db.receipt(req.project, req.ref_seq, &["start"])?;
    let plan = start.data.as_object().ok_or_else(|| anyhow!("start payload must be an object"))?;
    let series = plan.opt_str("series");
    if !plan.bool("separate_workers") || series.is_none() { bail!("use a registered assignment with separate workers"); }
    if actual != plan.str("input_digest") { bail!("the local input differs from the registered input"); }
    if plan.opt_str("model") != Some(req.model) || plan.opt_str("effort") != Some(req.effort) || plan.opt_str("profile") != Some(req.profile) {
        bail!("the declared setting or profile differs from the assignment");
    }
    let attempts = project_raw_attempts(&db.history(req.project, None, None)?)?;
    let orig = attempts.iter().find(|a| a.attempt == req.ref_seq).ok_or_else(|| anyhow!("assignment {} not found", req.ref_seq))?;
    if orig.state != AttemptState::Working { bail!("this assignment has already been submitted"); }
    if req.actor == start.actor { bail!("use a worker session separate from the coordinator"); }
    if orig.worker.as_deref().is_some_and(|w| w != req.actor) { bail!("another session owns this assignment"); }
    if attempts.iter().any(|o| {
        o.series() == series && o.objective() == plan.opt_str("objective") && o.attempt != req.ref_seq
            && (o.worker.as_deref() == Some(req.actor) || o.released_workers.iter().any(|w| w == req.actor))
    }) {
        bail!("use a separate worker for each side");
    }
    let replay = orig.claim.is_some();
    if !replay {
        let st_s = parse_rfc3339_epoch_secs(&start.received_iso).ok_or_else(|| anyhow!("invalid start timestamp"))?;
        if !now_unix_secs().checked_sub(st_s).is_some_and(|age| (0..MAX_AGE_SECS).contains(&age)) {
            bail!("this comparison has expired or has a future timestamp");
        }
    }
    let mut packet = if plan.contains_key("factor") { context(db, req.project, req.ref_seq, false)? } else { json!({}) };
    let rec = match orig.claim {
        Some(c) => c,
        None => db.append(
            req.project, &start.task, req.actor, &format!("claim/{}/{}", req.ref_seq, orig.release.unwrap_or(0)), "claim",
            &json!({ "ref": req.ref_seq, "input_digest": actual, "model": req.model, "effort": req.effort, "profile": req.profile }),
        )?,
    };
    tx.commit()?;
    let mut out = json!({
        "receipt": rec, "assignment": req.ref_seq, "replay": replay, "launched": false,
        "acceptance": plan.get("acceptance").cloned().unwrap_or(Value::Null),
        "method": plan.get("method").cloned().unwrap_or(Value::Null),
        "model": req.model, "effort": req.effort, "profile": req.profile,
    });
    if let (Some(dst), Some(src)) = (out.as_object_mut(), packet.as_object_mut()) {
        for (k, v) in src.iter_mut() { dst.insert(k.clone(), std::mem::take(v)); }
    }
    Ok(out)
}

/// Releases an unused separate-worker claim when no checkpoint or notes were recorded.
#[cfg(feature = "standalone-hub")]
pub fn release_unused(db: &mut HubDb, project: &str, actor: &str, ref_seq: i64, reason: &str) -> Result<Value> {
    let tx = db.transaction()?;
    let ev = db.receipt(project, ref_seq, &["claim"])?;
    let attempts = project_raw_attempts(&db.history(project, Some(&ev.task), None)?)?;
    let cur = attempts.last().ok_or_else(|| anyhow!("missing attempt for claim {ref_seq}"))?;
    if ev.actor != actor && cur.registrar.as_deref() != Some(actor) { bail!("only the assigned session or coordinator may release unused work"); }
    if cur.claim != Some(ref_seq) || cur.state != AttemptState::Working { bail!("this claim is no longer current"); }
    if cur.checkpoint.is_some() || !cur.notes.is_empty() { bail!("work already recorded; submit the outcome and preserve its costs"); }
    let rec = db.append(project, &ev.task, actor, &format!("release/{ref_seq}"), "release", &json!({ "ref": ref_seq, "reason": reason }))?;
    tx.commit()?;
    Ok(json!({ "receipt": rec, "assignment": cur.attempt, "released": true, "launched": false }))
}

#[cfg(feature = "standalone-hub")]
fn context_info(db: &HubDb, project: &str, factor: &str, source_receipt: i64, side: &str, rows: &[RawAttemptMeta], summary: bool) -> Result<Value> {
    let payload: Value = match factor {
        "procedure" => {
            let txt = db.receipt(project, source_receipt, &["note"])?.data.opt_str("procedure").map(str::to_owned)
                .ok_or_else(|| anyhow!("procedure missing on note {source_receipt}"))?;
            if side == "baseline" { json!({}) } else { json!({ "procedure": txt }) }
        }
        "repair" => {
            let f = rows.iter().find(|a| a.review == Some(source_receipt)).ok_or_else(|| anyhow!("review {source_receipt} not found"))?;
            let defect_ok = f.defect.as_deref().is_some_and(|d| d.starts_with("reasoning:") || d.starts_with("execution:") || d.starts_with("context:"));
            let ev_len = f.evidence.as_deref().map_or(usize::MAX, |e| e.chars().count());
            if f.verdict != Some(Verdict::Fail) || f.critical.unwrap_or(false) || f.reopened.unwrap_or(false) || !defect_ok || ev_len > 400 {
                bail!("use a current, noncritical failure with a specific, concise reviewed diagnosis");
            }
            let mut m = Map::new();
            m.insert("failed_response".into(), json!(f.result.as_deref().unwrap_or("")));
            if side == "candidate" { m.insert("diagnosis".into(), json!(f.evidence.as_deref().unwrap_or(""))); }
            Value::Object(m)
        }
        "checkpoint" => {
            let stop = db.receipt(project, source_receipt, &["checkpoint"])?;
            if side == "baseline" {
                const FIELDS: &[&str] = &["method", "acceptance", "feedback", "result", "observation", "evidence", "progress", "constraints", "next_step"];
                Value::Array(
                    db.history(project, Some(&stop.task), Some(source_receipt.saturating_sub(1)))?
                        .into_iter()
                        .map(|e| Value::Object(
                            e.data.as_object().map(|obj| {
                                FIELDS.iter().filter_map(|&f| obj.get(f).filter(|x| !x.is_null() && x.as_str() != Some("")).map(|v| (f.into(), v.clone()))).collect()
                            }).unwrap_or_default()
                        ))
                        .collect(),
                )
            } else {
                Value::Object(["progress", "constraints", "next_step"].into_iter().map(|f| (f.into(), jget(&stop.data, f))).collect())
            }
        }
        other => bail!("unsupported context factor '{other}'"),
    };
    let enc = if payload.as_object().is_some_and(Map::is_empty) { String::new() } else { canonical_py_json(&payload).map_err(|e| anyhow!("{e}"))? };
    let mut out = json!({ "context_bytes": enc.len(), "context_digest": Sha256Hex::hash_bytes(enc.as_bytes()).to_hex(), "provenance": source_receipt });
    if !summary {
        if let Some(m) = out.as_object_mut() { m.insert("context".into(), payload); }
    }
    Ok(out)
}

/// Inspects the context payload or byte-size delta for a context-comparison assignment or checkpoint.
#[cfg(feature = "standalone-hub")]
pub fn context(db: &HubDb, project: &str, ref_seq: i64, summary: bool) -> Result<Value> {
    let src = db.receipt(project, ref_seq, &["start", "checkpoint"])?;
    if src.kind == "checkpoint" {
        if !summary { bail!("use --summary to compare checkpoint size before enrollment"); }
        let hb = i64::try_from(context_info(db, project, "checkpoint", ref_seq, "baseline", &[], true)?.u64("context_bytes").unwrap_or(0)).unwrap_or(i64::MAX);
        let cb = i64::try_from(context_info(db, project, "checkpoint", ref_seq, "candidate", &[], true)?.u64("context_bytes").unwrap_or(0)).unwrap_or(i64::MAX);
        return Ok(json!({ "checkpoint": ref_seq, "history_bytes": hb, "checkpoint_bytes": cb, "change_bytes": cb.saturating_sub(hb), "measured_fidelity": Value::Null }));
    }
    let plan = src.data.as_object().ok_or_else(|| anyhow!("start payload must be an object"))?;
    let factor = plan.opt_str("factor").filter(|f| matches!(*f, "procedure" | "checkpoint" | "repair")).ok_or_else(|| anyhow!("expected an assignment comparing context"))?;
    let (sr, side) = (plan.i64("source_receipt").ok_or_else(|| anyhow!("missing source_receipt"))?, plan.opt_str("side").ok_or_else(|| anyhow!("missing side"))?);
    let rows = project_raw_attempts(&db.history(project, None, None)?)?;
    let cur = context_info(db, project, factor, sr, side, &rows, summary)?;
    if cur.get("provenance") != plan.get("provenance") || cur.get("context_digest") != plan.get("context_digest") {
        bail!("source review changed after enrollment");
    }
    Ok(cur)
}

/// Registers a paired evaluation series (`baseline` + `candidate`) matching `governance.py:register`.
#[cfg(feature = "standalone-hub")]
pub fn register_pair(db: &mut HubDb, req: &RegisterPairRequest<'_>) -> Result<Value> {
    let modes = usize::from(req.compare.is_some()) + usize::from(req.procedure.is_some()) + usize::from(req.checkpoint.is_some()) + usize::from(req.repair.is_some());
    if req.series.trim().is_empty() || modes != 1 { bail!("use --series with exactly one comparison"); }
    let data = req.data.as_object().ok_or_else(|| anyhow!("registration data must be a JSON object"))?;
    if data.opt_str("risk") != Some("low") { bail!("declare a low-risk class, profile, objective, source group and both settings"); }
    for &f in SCOPE_FIELDS.iter().chain(["objective", "source_group", "model", "effort"].iter()) {
        if !is_known_label(data.get(f)) { bail!("missing or unknown required field '{f}'"); }
    }
    let input_digest = data.opt_str("input_digest").filter(|s| core_gov::valid_digest(s))
        .ok_or_else(|| anyhow!("supply the lowercase SHA-256 of the frozen inputs"))?;
    let (base_model, base_effort) = (data.opt_str("model").unwrap_or("unknown"), data.opt_str("effort").unwrap_or("unknown"));
    let factor = if req.procedure.is_some() { "procedure" } else if req.checkpoint.is_some() { "checkpoint" } else if req.repair.is_some() { "repair" } else { "setting" };
    let (cand_model, cand_effort) = match req.compare {
        Some((cm, ce)) => {
            if cm == "unknown" || ce == "unknown" || (cm == base_model && ce == base_effort) { bail!("compare two distinct known settings"); }
            (cm, ce)
        }
        None => {
            if data.get("reuse").is_some_and(|v| !v.is_null()) { bail!("keep additional procedures out of a context comparison"); }
            (base_model, base_effort)
        }
    };
    let task_base = data.opt_str("task").ok_or_else(|| anyhow!("missing task name"))?;
    let mut tags: BTreeSet<String> = data.str_vec("tags").into_iter().collect();
    tags.insert("holdout".into());
    let mut base_map = data.clone();
    base_map.insert("tags".into(), Value::Array(tags.into_iter().map(Value::String).collect()));
    base_map.insert("series".into(), Value::String(req.series.into()));
    let source_receipt = req.procedure.or(req.checkpoint).or(req.repair);
    if let Some(sr) = source_receipt {
        base_map.insert("factor".into(), Value::String(factor.into()));
        base_map.insert("source_receipt".into(), json!(sr));
    }
    let (bt, ct) = (format!("{task_base}/baseline"), format!("{task_base}/candidate"));
    let mut baseline_plan = base_map.clone();
    baseline_plan.insert("task".into(), Value::String(bt.clone()));
    let mut candidate_plan = base_map.clone();
    candidate_plan.insert("task".into(), Value::String(ct.clone()));
    candidate_plan.insert("model".into(), Value::String(cand_model.into()));
    candidate_plan.insert("effort".into(), Value::String(cand_effort.into()));

    let order: [&str; 2] = if (Sha256Hex::hash_bytes(input_digest.as_bytes()).as_bytes()[31] & 1) == 1 { ["candidate", "baseline"] } else { ["baseline", "candidate"] };
    let tx = db.transaction()?;
    let rows = project_raw_attempts(&db.history(req.project, None, None)?)?;
    let existing: BTreeMap<&str, &RawAttemptMeta> = rows.iter().filter(|a| a.task == bt || a.task == ct).map(|a| (a.task.as_str(), a)).collect();

    let mut source_task = None;
    if let Some(sr) = req.checkpoint.or(req.repair) {
        let kinds: &[&str] = if req.checkpoint.is_some() { &["checkpoint"] } else { &["review", "correct"] };
        let src_ev = db.receipt(req.project, sr, kinds)?;
        source_task = Some(src_ev.task.clone());
        let orig: Vec<&RawAttemptMeta> = rows.iter().filter(|a| a.task == src_ev.task).collect();
        let src = orig.first().ok_or_else(|| anyhow!("source task missing"))?;
        if src.cohort != Cohort::Live || src.factor().is_some() || src.risk() != "low"
            || src.objective() != base_map.opt_str("objective") || src.source_group() != base_map.opt_str("source_group")
            || Some(src.role()) != base_map.opt_str("role") || src.input_digest() != Some(input_digest)
        {
            bail!("keep the low-risk source objective, input digest, source group and role");
        }
        if req.repair.is_some() {
            if orig.last().is_none_or(|l| l.review != Some(sr)) || src.acceptance() != base_map.opt_str("acceptance") {
                bail!("use the latest reviewed failure and its original class and rubric");
            }
            if orig.iter().all(|a| a.tokens.is_some()) {
                let ot = orig
                    .iter()
                    .try_fold(0u64, |acc, a| acc.checked_add(a.tokens.unwrap_or(0)))
                    .ok_or_else(|| anyhow!("original token total overflow"))?;
                baseline_plan.insert("original_tokens".into(), json!(ot));
                candidate_plan.insert("original_tokens".into(), json!(ot));
            }
        }
    }

    let (now_s, sep_new) = (now_unix_secs(), base_map.bool("separate_workers"));
    let (base_obj, base_sg) = (base_map.opt_str("objective"), base_map.opt_str("source_group"));
    for a in rows.iter().filter(|a| a.cohort == Cohort::Live && !a.extra.contains_key("ref")) {
        if a.series() == Some(req.series) {
            let exp = if a.side() == Some("candidate") { &candidate_plan } else { &baseline_plan };
            if a.model != exp.str("model") || a.effort != exp.str("effort") || a.factor().unwrap_or("setting") != factor
                || a.separate_workers != sep_new || (req.procedure.is_some() && a.source_receipt() != req.procedure)
            {
                bail!("a series fixes the task class, methods, profile and settings");
            }
            let fresh = parse_rfc3339_epoch_secs(&a.started)
                .and_then(|s| now_s.checked_sub(s))
                .is_some_and(|age| (0..MAX_AGE_SECS).contains(&age));
            if existing.is_empty() && !fresh {
                bail!("this series has expired or has a future timestamp; start a fresh comparison");
            }
        }
        if existing.contains_key(a.task.as_str()) || source_task.as_deref() == Some(a.task.as_str()) { continue; }
        if a.objective() == base_obj || a.input_digest() == Some(input_digest) { bail!("use a distinct objective and frozen input; resume the existing pair"); }
        if matches!(factor, "setting" | "procedure") && !a.is_holdout() && a.source_group() == base_sg { bail!("source group already in training"); }
    }

    let mut assignments = Map::new();
    for side in order {
        let mut plan = if side == "baseline" { baseline_plan.clone() } else { candidate_plan.clone() };
        plan.insert("side".into(), Value::String(side.into()));
        plan.insert("paired_setting".into(), if side == "baseline" { json!([cand_model, cand_effort]) } else { json!([base_model, base_effort]) });
        if let Some(sr) = source_receipt {
            if let Some(cobj) = context_info(db, req.project, factor, sr, side, &rows, true)?.as_object() {
                for (k, v) in cobj { plan.insert(k.clone(), v.clone()); }
            }
        }
        let (task_key, m_val, e_val) = (plan.str("task").to_owned(), plan.str("model").to_owned(), plan.str("effort").to_owned());
        let rec = db.record(req.project, req.actor, &format!("{}/{side}", req.key), "start", &Value::Object(plan))?;
        let mut side_out = json!({
            "receipt": rec, "task": task_key, "setting": [m_val, e_val],
            "state": existing.get(task_key.as_str()).map_or("working", |a| a.state.as_str()),
        });
        if let Some(m) = side_out.as_object_mut().filter(|_| sep_new) {
            m.insert("claimed".into(), json!(existing.get(task_key.as_str()).is_some_and(|a| a.claim.is_some())));
        }
        assignments.insert(side.into(), side_out);
    }
    let is_replay = !existing.is_empty();
    tx.commit()?;
    Ok(json!({
        "series": req.series, "replay": is_replay, "assignments": assignments,
        "suggested_order": if is_replay { Vec::<&str>::new() } else { order.to_vec() }, "launched": false,
    }))
}

#[cfg(feature = "standalone-hub")]
fn group_series_tasks<'a>(raw: &'a [RawAttemptMeta], name: &str) -> BTreeMap<String, BTreeMap<String, Vec<&'a RawAttemptMeta>>> {
    let mut by_task: BTreeMap<&str, Vec<&RawAttemptMeta>> = BTreeMap::new();
    for a in raw.iter().filter(|a| matches!(a.cohort, Cohort::Live | Cohort::Production)) { by_task.entry(a.task.as_str()).or_default().push(a); }
    let mut groups: BTreeMap<String, BTreeMap<String, Vec<&RawAttemptMeta>>> = BTreeMap::new();
    for h in by_task.into_values() {
        let Some(f) = h.first().filter(|f| f.series() == Some(name)) else { continue };
        if let (Some(obj), Some(side)) = (f.objective(), f.side()) {
            groups.entry(obj.into()).or_default().insert(side.into(), h);
        }
    }
    groups
}

#[cfg(feature = "standalone-hub")]
fn exact_sum<I: Iterator<Item = Option<u64>>>(mut it: I) -> Option<u64> {
    let first = it.next()??;
    it.try_fold(first, |acc, v| acc.checked_add(v?))
}

/// Summarizes a paired evaluation series using exact integer totals.
#[cfg(feature = "standalone-hub")]
pub fn series_summary(events: &[EventRecord], name: &str) -> Result<Value> {
    let raw = project_raw_attempts(events)?;
    let groups = group_series_tasks(&raw, name);
    if groups.is_empty() || !groups.values().all(|g| g.contains_key("baseline") && g.contains_key("candidate")) {
        bail!("series absent or missing an assignment");
    }
    let ready: Vec<_> = groups.values().filter(|g| g.values().all(|h| {
        h.last().and_then(|a| a.verdict).is_some_and(Verdict::is_scored) && h.iter().all(|a| a.state == AttemptState::Reviewed)
    })).collect();
    let changed = groups.values().filter(|g| g.values().any(|h| core_gov::changed_retry_meta(&h.iter().copied().map(raw_to_gov).collect::<Vec<_>>()))).count();
    let start_meta = groups.values().next().and_then(|g| g.get("baseline")).and_then(|h| h.first().copied()).ok_or_else(|| anyhow!("series missing baseline"))?;
    let factor = start_meta.factor().unwrap_or("setting");

    let mut sides_out = Map::new();
    for side in SIDES {
        let hs: Vec<_> = ready.iter().filter_map(|g| g.get(side)).collect();
        let atts: Vec<_> = hs.iter().flat_map(|h| h.iter().copied()).collect();
        let firsts: Vec<_> = hs.iter().filter_map(|h| h.first().copied()).collect();
        let wins = hs.iter().filter(|h| h.last().is_some_and(|a| a.is_accepted())).count();
        let tok = exact_sum(atts.iter().map(|a| a.tokens));
        let orig = if factor == "repair" { exact_sum(firsts.iter().map(|a| a.original_tokens())) } else { Some(0) };
        let whole_path = orig.zip(tok).and_then(|(o, t)| o.checked_add(t));
        let tpa = (wins > 0 && changed == 0 && ready.len() == groups.len())
            .then(|| whole_path.and_then(|c| (c > 0).then_some(c / u64::try_from(wins).unwrap_or(1))))
            .flatten();
        let mut s_obj = json!({
            "accepted": wins, "attempts": atts.len(), "tokens": tok, "original_tokens": orig,
            "whole_path_tokens": whole_path, "tokens_per_accept": tpa,
            "context_bytes": exact_sum(firsts.iter().map(|a| a.context_bytes())),
            "fresh": exact_sum(atts.iter().map(|a| a.fresh)),
        });
        if let Some(m) = s_obj.as_object_mut().filter(|_| start_meta.separate_workers) {
            let reg: Vec<_> = groups.values().filter_map(|g| g.get(side).and_then(|h| h.first().copied())).collect();
            m.insert("awaiting_pickup".into(), json!(reg.iter().filter(|a| a.claim.is_none()).count()));
            m.insert("returned_unused".into(), json!(reg.iter().map(|a| a.released_workers.len()).sum::<usize>()));
            m.insert("timed_reviews".into(), json!(atts.iter().filter(|a| a.review_timer.is_some()).count()));
        }
        sides_out.insert(side.into(), s_obj);
    }
    let (mut rescues, mut regressions) = (0usize, 0usize);
    for r in &ready {
        let (b, c) = (
            r.get("baseline").and_then(|h| h.last()).is_some_and(|a| a.is_accepted()),
            r.get("candidate").and_then(|h| h.last()).is_some_and(|a| a.is_accepted()),
        );
        if !b && c { rescues += 1; } else if b && !c { regressions += 1; }
    }
    let source_groups: BTreeSet<&str> = groups.values().filter_map(|g| g.get("baseline").and_then(|h| h.first()).and_then(|a| a.source_group())).collect();
    Ok(json!({
        "series": name, "factor": factor, "role": start_meta.role(), "objectives": groups.len(),
        "complete": ready.len(), "unfinished": groups.len().saturating_sub(ready.len()),
        "source_groups": source_groups.len(), "changed_retry_pairs": changed,
        "rescues": if changed > 0 { Value::Null } else { json!(rescues) },
        "regressions": if changed > 0 { Value::Null } else { json!(regressions) },
        "through": events.last().map_or(0, |e| e.seq.get()), "sides": sides_out,
    }))
}

/// Builds or loads the pairs specification JSON for [`compare_gate_db`] and [`pilot_enable`].
#[cfg(feature = "standalone-hub")]
pub fn spec_for(events: &[EventRecord], series: Option<&str>, path: Option<&Path>) -> Result<Value> {
    if path.is_some() == series.is_some() { bail!("choose a pairs file or --series NAME"); }
    if let Some(p) = path { return read_json_bom(p); }
    let series_name = series.unwrap_or("");
    let raw = project_raw_attempts(events)?;
    let groups = group_series_tasks(&raw, series_name);
    if groups.is_empty() { bail!("no registered objectives in series '{series_name}'"); }
    let mut pairs = Vec::with_capacity(groups.len());
    for sides in groups.values() {
        let (Some(bh), Some(ch)) = (sides.get("baseline"), sides.get("candidate")) else { bail!("registered pair incomplete"); };
        if bh[0].factor().is_some() || ch[0].factor().is_some() { bail!("use series for a context experiment; only worker pairs can enter a pilot"); }
        let (mut any_true, mut any_none) = (false, false);
        for a in bh.iter().chain(ch.iter()) {
            match a.critical { Some(true) => any_true = true, None => any_none = true, Some(false) => {} }
        }
        pairs.push(json!({
            "group": bh[0].source_group().unwrap_or(""),
            "critical": if any_true { json!(true) } else if any_none { Value::Null } else { json!(false) },
            "baseline": bh[0].task, "candidate": ch[0].task,
        }));
    }
    Ok(json!({ "series": series_name, "pairs": pairs }))
}

/// Evaluates the promotion gate against SQLite events and a pairs specification.
#[cfg(feature = "standalone-hub")]
pub fn compare_gate_db(db: &HubDb, project: &str, spec: &Value) -> Result<Value> {
    compare_gate_events(&db.history(project, None, None)?, spec)
}

#[cfg(feature = "standalone-hub")]
fn compare_gate_events(events: &[EventRecord], spec: &Value) -> Result<Value> {
    let compare_spec: CompareSpec = serde_json::from_value(spec.clone()).context("expected valid pairs specification object")?;
    let raw = project_raw_attempts(events)?;
    let mut by_task: BTreeMap<&str, Vec<GovernanceAttempt>> = BTreeMap::new();
    for a in &raw { by_task.entry(a.task.as_str()).or_default().push(raw_to_gov(a)); }
    let histories: Vec<Vec<GovernanceAttempt>> = by_task.into_values().collect();
    let res = core_gov::compare_gate(&histories, &compare_spec, now_unix_secs(), &default_runtime_stamp(), events.last().map_or(0, |e| e.seq.get()))
        .map_err(|e| anyhow!("{e}"))?;

    let expires_iso = res.evidence_expires_epoch.and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok()).and_then(|dt| dt.format(&Rfc3339).ok()).unwrap_or_default();
    let scope_json = res.baseline.as_ref().and_then(|_| {
        let first_base = compare_spec.pairs.first()?.baseline.as_str();
        let left = raw.iter().find(|a| a.task == first_base)?;
        let mut sm: Map<String, Value> = SCOPE_FIELDS.iter().chain(CONTEXT_FIELDS.iter()).filter_map(|&f| left.extra.get(f).map(|v| (f.into(), v.clone()))).collect();
        if let Some(r) = left.reuse() { sm.insert("reuse".into(), json!(r)); }
        Some(Value::Object(sm))
    });
    let mut out = serde_json::to_value(&res).context("failed to encode gate result")?;
    if let Some(m) = out.as_object_mut() {
        m.retain(|_, v| !v.is_null());
        m.remove("evidence_expires_epoch");
        m.insert("evidence_expires".into(), Value::String(expires_iso));
        m.insert("sample_plan".into(), sample_plan());
        if let Some(sc) = scope_json { m.insert("scope".into(), sc); }
        if let Some(iv) = res.estimated_quality_interval {
            m.insert("estimated_quality_interval".into(), json!([scaled_json_num(micro_to_bps(iv.lower_micro), 4, false), scaled_json_num(micro_to_bps(iv.upper_micro), 4, false)]));
        }
    }
    Ok(out)
}

#[cfg(feature = "standalone-hub")]
fn sync_pop_entry(
    raw: &RawAttemptMeta,
    pop: &mut Vec<Vec<Attempt>>,
    task_to_pop: &mut BTreeMap<String, usize>,
    by_bucket: &mut BTreeMap<(String, u8, u8), Vec<usize>>,
) -> Option<(usize, bool)> {
    if !matches!(raw.cohort, Cohort::Live | Cohort::Production) || raw.is_holdout() { return None; }
    let att = raw_to_core_attempt(raw)?;
    let (pop_idx, is_new) = match task_to_pop.get(&att.task).copied() {
        Some(i) => (i, false),
        None => {
            let i = pop.len();
            by_bucket.entry((att.family.clone(), att.complexity, att.difficulty)).or_default().push(i);
            task_to_pop.insert(att.task.clone(), i);
            pop.push(Vec::new());
            (i, true)
        }
    };
    let group = &mut pop[pop_idx];
    if let Some(slot) = group.iter_mut().find(|a| a.attempt == att.attempt) { *slot = att; } else { group.push(att); }
    let mut seen_scored = BTreeSet::new();
    for a in group.iter_mut() {
        a.stage = if matches!(a.cohort, Cohort::Matched | Cohort::Historical | Cohort::Eligible) {
            Stage::Comparison
        } else if a.verdict == Some(Verdict::Environment) {
            Stage::Environment
        } else {
            let st = if seen_scored.contains(&a.cohort) { Stage::Retry } else { Stage::Start };
            if a.verdict.is_some() { seen_scored.insert(a.cohort); }
            st
        };
    }
    Some((pop_idx, is_new))
}

#[cfg(feature = "standalone-hub")]
fn update_incremental_units(
    pop: &[Vec<Attempt>],
    pop_idx: usize,
    is_new: bool,
    pop_units: &mut Vec<Vec<usize>>,
    task_to_unit: &mut Vec<usize>,
    seen_links: &mut BTreeMap<(u8, String), usize>,
    unfinished: &mut BTreeSet<EventSeq>,
) {
    if is_new {
        let uid = pop_units.len();
        pop_units.push(vec![pop_idx]);
        task_to_unit.push(uid);
    }
    if let Some(first) = pop.get(pop_idx).and_then(|h| h.first()) {
        for (tag, opt_val) in [(0u8, first.objective.as_deref()), (1u8, first.input_digest.as_deref())] {
            if let Some(val) = opt_val.filter(|s| !s.is_empty() && *s != "unknown") {
                let key = (tag, val.to_owned());
                if let Some(&prev) = seen_links.get(&key) {
                    let (mut ua, mut ub) = (task_to_unit[pop_idx], task_to_unit[prev]);
                    if ua != ub {
                        if pop_units[ua].len() < pop_units[ub].len() { std::mem::swap(&mut ua, &mut ub); }
                        let moved = std::mem::take(&mut pop_units[ub]);
                        for m in moved {
                            task_to_unit[m] = ua;
                            pop_units[ua].push(m);
                        }
                    }
                } else {
                    seen_links.insert(key, pop_idx);
                }
            }
        }
    }
    let uid = task_to_unit[pop_idx];
    let unit = &pop_units[uid];
    for &m in unit {
        if let Some(a) = pop.get(m).and_then(|h| h.first()) { unfinished.remove(&a.attempt); }
    }
    if unit.len() > 1 {
        let is_unf = unit.iter().any(|&m| {
            pop.get(m).is_none_or(|h| {
                first_scored(h).is_none() || h.last().is_some_and(|l| l.state != AttemptState::Reviewed)
            })
        });
        if is_unf {
            for &m in unit {
                if let Some(a) = pop.get(m).and_then(|h| h.first()) { unfinished.insert(a.attempt); }
            }
        }
    }
}

/// Runs a chronological zero-float backtest over `project` events using incremental union-find units.
#[cfg(feature = "standalone-hub")]
pub fn backtest_db(db: &HubDb, project: &str) -> Result<Value> {
    let events = db.history(project, None, None)?;
    let attempts = project_attempts(&events).map_err(|e| anyhow!("{e}"))?;
    let att_by_seq: BTreeMap<i64, &Attempt> = attempts.iter().map(|a| (a.attempt.get(), a)).collect();

    let (mut proj, mut pop, mut task_to_pop, mut by_bucket) = (RawProjector::default(), Vec::new(), BTreeMap::new(), BTreeMap::new());
    let (mut pop_units, mut task_to_unit, mut seen_links, mut unfinished) = (Vec::new(), Vec::new(), BTreeMap::new(), BTreeSet::new());
    let (mut abstain, mut different, mut pending, mut starts) = (0usize, 0usize, 0usize, 0usize);
    let mut by_family: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();

    for ev in &events {
        if ev.kind == "start"
            && ev.data.opt_str("call").is_none_or(str::is_empty)
            && !ev.data.str_vec("tags").iter().any(|t| t == "holdout")
        {
            starts += 1;
            let now_s = parse_rfc3339_epoch_secs(&ev.received_iso).unwrap_or(0);
            let key = (
                normalize_family_lossy(ev.data.opt_str("family").unwrap_or("general")),
                ev.data.u64("complexity").and_then(|v| u8::try_from(v).ok()).unwrap_or(0),
                ev.data.u64("difficulty").and_then(|v| u8::try_from(v).ok()).unwrap_or(0),
            );
            let cands = by_bucket.get(&key).map_or(&[][..], Vec::as_slice);
            let q = RecommendQuery {
                operation: ev.data.opt_str("operation"), role: ev.data.opt_str("role"),
                sources: ev.data.opt_str("sources"), risk: ev.data.opt_str("risk"),
                profile: ev.data.opt_str("profile"), ..Default::default()
            };
            match (recommend_with_units(&pop, cands, &q, now_s, &pop_units, &unfinished, &task_to_unit).recommendation, att_by_seq.get(&ev.seq.get())) {
                (None, _) => abstain += 1,
                (Some(pick), Some(actual)) if actual.model != pick.model || actual.effort != pick.effort => different += 1,
                (Some(_), Some(actual)) if !actual.verdict.is_some_and(Verdict::is_scored) => pending += 1,
                (Some(pick), Some(actual)) => {
                    let p = laplace_fixed3(pick.passed, pick.starts).thousandths();
                    by_family.entry(actual.family.clone()).or_default().push((p, if accepted(actual) { 1_000 } else { 0 }));
                }
                _ => {}
            }
        }
        if let Ok((a, b)) = proj.push(ev) {
            for idx in a.into_iter().chain(b) {
                let Some(raw) = proj.attempts.get(idx) else { continue };
                if let Some((pop_idx, is_new)) = sync_pop_entry(raw, &mut pop, &mut task_to_pop, &mut by_bucket) {
                    update_incremental_units(&pop, pop_idx, is_new, &mut pop_units, &mut task_to_unit, &mut seen_links, &mut unfinished);
                }
            }
        }
    }

    let mut fam_out = Map::new();
    for (fam, rows) in by_family {
        let n = u64::try_from(rows.len()).unwrap_or(1);
        let brier_micro = rows.iter().map(|&(p, y)| { let d = i128::from(p) - i128::from(y); u128::try_from(d * d).unwrap_or(0) }).sum::<u128>() / u128::from(n);
        let passed = u64::try_from(rows.iter().filter(|&&(_, y)| y == 1_000).count()).unwrap_or(u64::MAX);
        fam_out.insert(fam, json!({ "matched": rows.len(), "passed": passed, "brier_micro": brier_micro }));
    }
    Ok(json!({ "starts": starts, "abstained": abstain, "different_unobserved": different, "unscored": pending, "by_family": fam_out }))
}

fn pilot_current_conn(conn: &Connection, project: &str) -> Result<Value> {
    ensure_governance_tables(conn)?;
    match conn
        .prepare_cached("SELECT seq, body FROM policy_history WHERE project=?1 ORDER BY seq DESC LIMIT 1")?
        .query_row(params![project], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .optional()?
    {
        Some((seq, body)) => {
            let mut val: Value = serde_json::from_str(&body)?;
            if let Some(m) = val.as_object_mut() { m.insert("version".into(), json!(seq)); }
            Ok(val)
        }
        None => Ok(json!({ "active": false, "reason": "default routing" })),
    }
}

fn pilot_append_conn(conn: &Connection, project: &str, actor: &str, body: &Value) -> Result<Value> {
    let encoded = canonical_py_json(body).map_err(|e| anyhow!("pilot policy JSON encoding failed: {e}"))?;
    conn.prepare_cached("INSERT INTO policy_history(project, received, actor, body) VALUES (?1,?2,?3,?4)")?
        .execute(params![project, now_rfc3339()?, actor, encoded])?;
    pilot_current_conn(conn, project)
}

fn pilot_stop_conn(conn: &Connection, project: &str, actor: &str, policy: &Value, reason: &str) -> Result<Value> {
    pilot_append_conn(conn, project, actor, &json!({ "active": false, "previous": jget(policy, "version"), "restored": jget(policy, "baseline"), "reason": reason }))
}

fn pilot_check_with_attempts(conn: &Connection, project: &str, actor: &str, need_all_attempts: bool) -> Result<(Value, Vec<RawAttemptMeta>)> {
    let policy = pilot_current_conn(conn, project)?;
    if !policy.bool("active") { return Ok((policy, Vec::new())); }
    let pver = policy.i64("version");
    let through = policy.i64("through").unwrap_or(0);
    let ev_tasks: BTreeSet<&str> = policy.get("evidence").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let (attempts, pilot_gov, ev_changed) = if need_all_attempts {
        let events = query_events(conn, project, None, None)?;
        let attempts = project_raw_attempts(&events)?;
        let pilot_tasks: BTreeSet<&str> = attempts.iter().filter(|a| pver.is_some() && a.pilot_version() == pver).map(|a| a.task.as_str()).collect();
        let pilot_gov: Vec<GovernanceAttempt> = attempts.iter().filter(|a| pilot_tasks.contains(a.task.as_str())).map(raw_to_gov).collect();
        let ev_changed = events.iter().any(|e| e.seq.get() > through && ev_tasks.contains(e.task.as_str()) && e.kind != "note");
        (attempts, pilot_gov, ev_changed)
    } else {
        let mut pilot_tasks = Vec::<String>::new();
        if let Some(pv) = pver {
            let mut st = conn.prepare_cached(
                "SELECT DISTINCT task FROM events WHERE project=?1 AND kind IN ('start','retry') AND json_valid(payload) AND json_extract(payload,'$.pilot_version')=?2",
            )?;
            for r in st.query_map(params![project, pv], |r| r.get::<_, String>(0))? { pilot_tasks.push(r?); }
        }
        let mut pilot_gov = Vec::new();
        for t in &pilot_tasks {
            let evs = query_events(conn, project, Some(t), None)?;
            pilot_gov.extend(project_raw_attempts(&evs)?.iter().map(raw_to_gov));
        }
        let mut ev_changed = false;
        if !ev_tasks.is_empty() {
            let mut st = conn.prepare_cached("SELECT task FROM events WHERE project=?1 AND seq>?2 AND kind!='note'")?;
            for r in st.query_map(params![project, through], |r| r.get::<_, String>(0))? {
                if ev_tasks.contains(r?.as_str()) { ev_changed = true; break; }
            }
        }
        (Vec::new(), pilot_gov, ev_changed)
    };
    let pol = PilotPolicy {
        version: pver.and_then(|v| u64::try_from(v).ok()).unwrap_or(0), active: true, reason: None,
        algorithm: policy.str("algorithm").into(), runtime: policy.str("runtime").into(), through,
        expires_epoch: policy.opt_str("expires").and_then(parse_rfc3339_epoch_secs).unwrap_or(i64::MIN),
        allowance: policy.u64("allowance").unwrap_or(0), peak: policy.u64("peak").unwrap_or(0),
    };
    let out = match core_gov::pilot_check_decision(&pol, &pilot_gov, ev_changed, now_unix_secs(), POLICY, &default_runtime_stamp()) {
        PilotCheckDecision::Stop { reason } => pilot_stop_conn(conn, project, actor, &policy, &reason)?,
        PilotCheckDecision::Active { spent, remaining, outstanding } => {
            let mut v = policy;
            if let Some(m) = v.as_object_mut() {
                m.insert("spent".into(), json!(spent));
                m.insert("remaining".into(), json!(remaining));
                m.insert("outstanding".into(), json!(outstanding));
            }
            v
        }
        PilotCheckDecision::Inactive { .. } => policy,
    };
    Ok((out, attempts))
}

/// Checks invariants for any active pilot policy using an existing connection and rolls back if violated.
pub(crate) fn pilot_check_conn(conn: &Connection, project: &str, actor: &str) -> Result<Value> {
    Ok(pilot_check_with_attempts(conn, project, actor, false)?.0)
}

/// Checks active pilot invariants and automatically rolls back if violated.
#[cfg(feature = "standalone-hub")]
pub fn pilot_check(db: &mut HubDb, project: &str, actor: &str) -> Result<Value> {
    let tx = db.transaction()?;
    let res = pilot_check_conn(tx.conn(), project, actor)?;
    tx.commit()?;
    Ok(res)
}

/// Returns the current pilot status after running invariant checks.
#[cfg(feature = "standalone-hub")]
pub fn pilot_status(db: &mut HubDb, project: &str, actor: Option<&str>) -> Result<Value> {
    pilot_check(db, project, actor.unwrap_or("local"))
}

/// Stops an active pilot with an explicit reason.
#[cfg(feature = "standalone-hub")]
pub fn pilot_stop(db: &mut HubDb, project: &str, actor: &str, reason: &str) -> Result<Value> {
    if actor.trim().is_empty() { bail!("identify the approving session"); }
    let tx = db.transaction()?;
    let policy = pilot_check_conn(tx.conn(), project, actor)?;
    let out = if policy.bool("active") { pilot_stop_conn(tx.conn(), project, actor, &policy, reason)? } else { policy };
    tx.commit()?;
    Ok(out)
}

/// Enables a new pilot policy after verifying the promotion gate manifest.
#[cfg(feature = "standalone-hub")]
pub fn pilot_enable(db: &mut HubDb, req: &PilotEnableRequest<'_>) -> Result<Value> {
    if req.actor.trim().is_empty() { bail!("identify the approving session"); }
    if !(1..=10).contains(&req.percent) { bail!("pilot percent must be within 1..=10"); }
    let tx = db.transaction()?;
    if pilot_check_conn(tx.conn(), req.project, req.actor)?.bool("active") { bail!("stop the existing pilot before another activation"); }
    let events = db.history(req.project, None, None)?;
    let spec = spec_for(&events, req.series, req.path)?;
    let gate = compare_gate_events(&events, &spec)?;
    if !gate.bool("eligible_for_review") || gate.opt_str("manifest") != Some(req.manifest) { bail!("pilot requires a current, eligible comparison manifest"); }
    let peak = gate.u64("peak_tokens").unwrap_or(0);
    if req.allowance < peak { bail!("pilot allowance cannot fund one observed peak"); }
    let now = OffsetDateTime::now_utc();
    let gate_exp = gate.opt_str("evidence_expires").and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok()).ok_or_else(|| anyhow!("missing gate expiration"))?;
    let expires = (now + Duration::days(14)).min(gate_exp);
    if now >= expires { bail!("supporting evidence expired before approval"); }
    let evidence: Vec<String> = spec.get("pairs").and_then(Value::as_array).map(|arr| {
        arr.iter().flat_map(|p| ["baseline", "candidate"].into_iter().filter_map(move |s| p.opt_str(s).map(str::to_owned))).collect()
    }).unwrap_or_default();
    let body = json!({
        "active": true, "algorithm": POLICY, "runtime": jget(&gate, "runtime"), "through": jget(&gate, "through"),
        "expires": expires.format(&Rfc3339)?, "allowance": req.allowance, "approval": req.approval, "manifest": req.manifest,
        "scope": jget(&gate, "scope"), "candidate": jget(&gate, "candidate"), "baseline": jget(&gate, "baseline"),
        "peak": peak, "percent": req.percent, "evidence": evidence,
    });
    let out = pilot_append_conn(tx.conn(), req.project, req.actor, &body)?;
    tx.commit()?;
    Ok(out)
}

#[cfg(feature = "standalone-hub")]
fn check_pilot_budget(policy: &Value, cap: Option<u8>) -> Result<u8> {
    let budget = PilotBudget { allowance: policy.u64("allowance").unwrap_or(0), spent: policy.u64("spent").unwrap_or(0), reserved: 0 };
    let _ = core_gov::pilot_budget_reserve(budget, policy.u64("peak").unwrap_or(0), policy.u64("outstanding").unwrap_or(0), cap).map_err(|e| anyhow!("{e}"))?;
    cap.ok_or_else(|| anyhow!("refresh capacity or wait for more allowance"))
}

#[cfg(feature = "standalone-hub")]
fn check_pilot_replay(db: &HubDb, project: &str, key: &str, kind: &str, actor: &str, digest: &str, msg: &str) -> Result<Option<Value>> {
    let Some(prev) = db.find_by_request(project, key)? else { return Ok(None); };
    if prev.kind == kind && prev.actor == actor && prev.data.opt_str("pilot_request") == Some(digest) {
        return Ok(Some(json!({ "held": true, "receipt": prev.seq.get(), "replay": true, "reason": msg })));
    }
    bail!("request key used for a different assignment")
}

#[cfg(feature = "standalone-hub")]
fn stamp_pilot_fields(map: &mut Map<String, Value>, policy: &Value, digest: String, pct: u8) {
    for (k, v) in [
        ("pilot_version", jget(policy, "version")), ("pilot_request", Value::String(digest)),
        ("capacity_percent", json!(pct)), ("policy_manifest", jget(policy, "manifest")), ("through", jget(policy, "through")),
    ] {
        map.insert(k.into(), v);
    }
}

/// Allocates a new pilot start assignment with deterministic sampling and capacity checks.
#[cfg(feature = "standalone-hub")]
pub fn pilot_allocate(db: &mut HubDb, req: &PilotAllocateRequest<'_>) -> Result<Value> {
    let tx = db.transaction()?;
    let orig_dig = digest_value(req.data).map_err(|e| anyhow!("{e}"))?.to_hex();
    let (policy, existing) = pilot_check_with_attempts(tx.conn(), req.project, req.actor, true)?;
    if !policy.bool("active") {
        tx.commit()?;
        return Ok(json!({ "held": true, "active": false, "reason": policy.get("reason").cloned().unwrap_or(json!("inactive")) }));
    }
    if let Some(rep) = check_pilot_replay(db, req.project, req.key, "start", req.actor, &orig_dig, "already assigned; resume the original task without dispatching again")? {
        tx.commit()?;
        return Ok(rep);
    }
    let data = req.data.as_object().ok_or_else(|| anyhow!("pilot task data must be an object"))?;
    let scope = policy.get("scope").and_then(Value::as_object).ok_or_else(|| anyhow!("pilot policy missing scope"))?;
    if data.opt_str("risk") != Some("low") || SCOPE_FIELDS.iter().chain(CONTEXT_FIELDS.iter()).chain(["reuse"].iter()).any(|&f| data.get(f) != scope.get(f)) {
        bail!("task is outside the approved low-risk class");
    }
    let input_dig = data.str("input_digest");
    if data.str_vec("tags").iter().any(|t| t == "holdout") || !is_known_label(data.get("objective")) || !is_known_label(data.get("source_group")) || !core_gov::valid_digest(input_dig) {
        bail!("supply a fresh objective, source group and lowercase input SHA-256 outside the evaluation set");
    }
    let obj_str = data.opt_str("objective");
    if existing.iter().any(|a| a.input_digest() == Some(input_dig) || a.objective() == obj_str) {
        bail!("duplicate pilot input or objective; resume the original task");
    }
    let pct = check_pilot_budget(&policy, req.capacity_percent)?;
    let sample_hash = digest_value(&json!([policy.str("manifest"), obj_str])).map_err(|e| anyhow!("{e}"))?;
    let sb = sample_hash.as_bytes();
    let sample_u64 = u64::from_be_bytes([sb[24], sb[25], sb[26], sb[27], sb[28], sb[29], sb[30], sb[31]]);
    let pct_limit = u128::from(policy.u64("percent").unwrap_or(0).min(100));
    let sampled = ((u128::from(sample_u64) * 100) >> 64) < pct_limit;
    let pick_key = if sampled { "candidate" } else { "baseline" };
    let pick = policy.get(pick_key).and_then(Value::as_array).filter(|a| a.len() == 2).ok_or_else(|| anyhow!("pilot policy missing {pick_key} setting"))?;
    let baseline = policy.get("baseline").and_then(Value::as_array).filter(|a| a.len() == 2).ok_or_else(|| anyhow!("pilot policy missing baseline setting"))?;

    let mut sel = data.clone();
    stamp_pilot_fields(&mut sel, &policy, orig_dig, pct);
    sel.insert("proposed".into(), Value::Array(pick.clone()));
    sel.insert("sampled".into(), json!(sampled));
    if !is_known_label(sel.get("override_reason")) {
        if sel.opt_str("model") != baseline[0].as_str() || sel.opt_str("effort") != baseline[1].as_str() {
            bail!("expected approved baseline or an explicit override reason");
        }
        sel.insert("model".into(), pick[0].clone());
        sel.insert("effort".into(), pick[1].clone());
    }
    let seq = db.record(req.project, req.actor, req.key, "start", &Value::Object(sel.clone()))?;
    tx.commit()?;
    Ok(json!({
        "receipt": seq, "event": "start", "project": req.project, "policy": jget(&policy, "version"),
        "model": sel.get("model").cloned().unwrap_or(Value::Null), "effort": sel.get("effort").cloned().unwrap_or(Value::Null),
        "proposed": pick, "override": sel.get("override_reason").cloned().unwrap_or(Value::Null), "sampled": sampled,
    }))
}

/// Allocates a pilot retry assignment matching `governance.py:pilot_retry`.
#[cfg(feature = "standalone-hub")]
pub fn pilot_retry(db: &mut HubDb, req: &PilotRetryRequest<'_>) -> Result<Value> {
    let tx = db.transaction()?;
    let policy = pilot_check_conn(tx.conn(), req.project, req.actor)?;
    if !policy.bool("active") || policy.i64("version") != Some(req.original_pilot_version) {
        tx.commit()?;
        return Ok(json!({ "held": true, "reason": "original pilot expired, stopped or superseded" }));
    }
    let req_dig = digest_value(req.data).map_err(|e| anyhow!("{e}"))?.to_hex();
    if let Some(rep) = check_pilot_replay(db, req.project, req.key, "retry", req.actor, &req_dig, "already assigned; resume the original retry")? {
        tx.commit()?;
        return Ok(rep);
    }
    let pct = check_pilot_budget(&policy, req.capacity_percent)?;
    let mut data = req.data.as_object().cloned().ok_or_else(|| anyhow!("retry data must be an object"))?;
    let cur_setting = json!([data.get("model").cloned().unwrap_or(Value::Null), data.get("effort").cloned().unwrap_or(Value::Null)]);
    if policy.get("candidate") != Some(&cur_setting) && policy.get("baseline") != Some(&cur_setting) && !is_known_label(data.get("override_reason")) {
        bail!("record an override reason before using an untested repair setting");
    }
    stamp_pilot_fields(&mut data, &policy, req_dig, pct);
    let seq = db.record(req.project, req.actor, req.key, "retry", &Value::Object(data.clone()))?;
    tx.commit()?;
    Ok(json!({
        "receipt": seq, "event": "retry", "project": req.project, "policy": jget(&policy, "version"),
        "model": data.get("model").cloned().unwrap_or(Value::Null), "effort": data.get("effort").cloned().unwrap_or(Value::Null),
        "override": data.get("override_reason").cloned().unwrap_or(Value::Null),
    }))
}

#[cfg(feature = "standalone-hub")]
fn forecasts_from_attempts(db: &HubDb, project: &str, raw: &[RawAttemptMeta]) -> Result<Vec<ForecastRow>> {
    if !db.has_table("forecasts")? { return Ok(Vec::new()); }
    let linked: BTreeMap<(&str, Option<i64>), &RawAttemptMeta> = raw
        .iter()
        .filter(|a| a.cohort == Cohort::Production)
        .map(|a| ((a.task.as_str(), a.extra.i64("assigned_at")), a))
        .collect();
    let mut stmt = db.conn().prepare_cached("SELECT seq, task, payload FROM forecasts WHERE project=?1 ORDER BY seq")?;
    let mut out = Vec::new();
    for item in stmt.query_map(params![project], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
        let (seq, task, payload) = item?;
        let mut body: Value = serde_json::from_str(&payload)?;
        let prod_key = format!("legacy/production/{task}");
        let ans = linked.get(&(prod_key.as_str(), body.i64("assigned_at"))).copied().filter(|a| {
            body.get("scope").and_then(Value::as_object).is_some_and(|s| {
                s.opt_str("family") == Some(a.family())
                    && s.u64("complexity") == Some(u64::from(a.complexity()))
                    && s.u64("difficulty") == Some(u64::from(a.difficulty()))
            })
        });
        let matched = body.get("recommendation").and_then(Value::as_object).zip(ans)
            .map(|(p, a)| p.opt_str("model") == Some(a.model.as_str()) && p.opt_str("effort") == Some(a.effort.as_str()));
        if let Some(m) = body.as_object_mut() {
            m.insert("forecast".into(), json!(seq));
            m.insert("task".into(), Value::String(task.clone()));
            m.insert("actual".into(), ans.map_or(Value::Null, |a| json!([a.model, a.effort])));
            m.insert("outcome".into(), ans.and_then(|a| a.verdict).map_or(Value::Null, |v| json!(v.as_str())));
            m.insert("matched".into(), json!(matched));
        }
        out.push(ForecastRow { forecast: seq, task, body });
    }
    Ok(out)
}

/// Lists stored forecasts enriched with matched production outcomes (`analytics.py:forecasts`).
#[cfg(feature = "standalone-hub")]
pub fn forecasts_list(db: &HubDb, project: &str) -> Result<Vec<ForecastRow>> {
    if !db.has_table("forecasts")? { return Ok(Vec::new()); }
    forecasts_from_attempts(db, project, &project_raw_attempts(&db.history(project, None, None)?)?)
}

/// Computes the DB-backed outcomes summary matching `analytics.py:outcomes_report`.
#[cfg(feature = "standalone-hub")]
pub fn outcomes_report_db(db: &HubDb, project: &str) -> Result<Value> {
    let events = db.history(project, None, None)?;
    let attempts = project_raw_attempts(&events)?;
    let fc = forecasts_from_attempts(db, project, &attempts)?;
    let (mut queue_runs, mut queue_calls, mut queue_stopped, mut through_run) = (0usize, 0usize, 0usize, None);
    if db.has_table("queue_runs")? {
        let mut stmt = db.conn().prepare_cached("SELECT seq, body FROM queue_runs WHERE project=?1 ORDER BY seq")?;
        for item in stmt.query_map(params![project], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
            let (seq, body_str) = item?;
            queue_runs += 1;
            through_run = Some(seq);
            if let Ok(v) = serde_json::from_str::<Value>(&body_str) {
                queue_calls = queue_calls.saturating_add(usize::try_from(v.u64("calls").unwrap_or(0)).unwrap_or(0));
                if v.bool("stopped") { queue_stopped += 1; }
            }
        }
    }
    let live_starts: Vec<_> = attempts.iter().filter(|a| a.cohort == Cohort::Live && !a.extra.contains_key("ref") && a.factor().is_none()).collect();
    let research_calls: BTreeSet<&str> = attempts.iter().filter_map(|a| a.call()).collect();
    Ok(json!({
        "through": events.last().map_or(0, |e| e.seq.get()),
        "classification": {
            "overrides": live_starts.iter().filter(|a| is_known_label(a.extra.get("override_reason"))).count(),
            "known_source_counts": live_starts.iter().filter(|a| a.extra.get("source_count").is_some_and(|v| !v.is_null())).count(),
        },
        "research": { "calls": research_calls.len(), "answers": attempts.iter().filter(|a| a.call().is_some()).count() },
        "forecasts": {
            "recorded": fc.len(),
            "abstained": fc.iter().filter(|f| f.body.get("recommendation").is_none_or(Value::is_null)).count(),
            "linked": fc.iter().filter(|f| f.body.get("actual").is_some_and(|v| !v.is_null())).count(),
        },
        "queue": {
            "runs": queue_runs, "calls": queue_calls, "stopped": queue_stopped, "through_run": through_run,
            "coverage": if queue_runs > 0 { "explicit runs since instrumentation" } else { "no recorded runs" },
        },
        "corrections": events.iter().filter(|e| e.kind == "correct").count(),
    }))
}
