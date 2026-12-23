//! DB-backed paired experiment registration, promotion gate, chronological backtest,
//! pilot opt-in ledger, forecasts, and outcomes reporting matching `governance.py`
//! and `analytics.py`.
//!
//! All statistics use exact integer arithmetic (zero floats). Pure math helpers such
//! as `quality_bounds`, `changed_retry`, and `review_hold` can delegate to
//! `longhorizen_core::governance` once that module lands.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use longhorizen_core::analytics::{RecommendQuery, laplace_fixed3, recommend};
use longhorizen_core::canonical_json::{canonical_py_json, digest_value};
use longhorizen_core::ledger::{EventRecord, parse_rfc3339_epoch_secs, project_attempts};
use longhorizen_core::types::{AttemptState, Cohort, MAX_AGE_SECS, POLICY, Sha256Hex, Verdict};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

use crate::db::{HubDb, RawAttemptMeta, now_rfc3339, project_raw_attempts};

/// Sides of a paired experiment.
pub const SIDES: [&str; 2] = ["baseline", "candidate"];

/// Minimum complete paired objectives required for the promotion gate.
pub const MIN_PAIRS: usize = 30;

/// Quality noninferiority margin in basis points (`200` = `0.02`).
pub const QUALITY_MARGIN_BPS: i64 = 200;

/// Paired z-value scaled by `10_000` (`22_414` = `2.2414`).
const PAIRED_Z_NUM: u128 = 22_414;
const PAIRED_Z_SCALE: u128 = 10_000;

const SCOPE_FIELDS: &[&str] = &[
    "family",
    "complexity",
    "difficulty",
    "operation",
    "role",
    "sources",
    "profile",
];

const CONTEXT_FIELDS: &[&str] = &[
    "source_count",
    "contract_version",
    "harness_version",
    "tools",
    "method",
    "rubric",
    "reversible",
];

/// Schema DDL matching live `governance.py:495` (`policy_history`) and
/// `analytics.py:194,293` (`forecasts`, `queue_runs`).
const GOVERNANCE_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS policy_history(
    seq INTEGER PRIMARY KEY,
    project TEXT,
    received TEXT,
    actor TEXT,
    body TEXT
);
CREATE TABLE IF NOT EXISTS forecasts(
    seq INTEGER PRIMARY KEY,
    project TEXT,
    task TEXT,
    payload TEXT
);
CREATE TABLE IF NOT EXISTS queue_runs(
    seq INTEGER PRIMARY KEY,
    project TEXT,
    received TEXT,
    cutoff INTEGER,
    pin TEXT,
    body TEXT
);
";

/// Parameters for [`claim`].
#[derive(Debug, Clone)]
pub struct ClaimRequest<'a> {
    /// Project name.
    pub project: &'a str,
    /// Claiming worker actor identity.
    pub actor: &'a str,
    /// Receipt sequence ID of the `start` event.
    pub ref_seq: i64,
    /// Local path to frozen input file whose SHA-256 is verified.
    pub input_file: &'a Path,
    /// Declared model name.
    pub model: &'a str,
    /// Declared effort tier.
    pub effort: &'a str,
    /// Declared execution profile.
    pub profile: &'a str,
}

/// Parameters for [`register_pair`].
#[derive(Debug, Clone)]
pub struct RegisterPairRequest<'a> {
    /// Project name.
    pub project: &'a str,
    /// Coordinator actor identity.
    pub actor: &'a str,
    /// Stable idempotency key prefix.
    pub key: &'a str,
    /// Base task payload object.
    pub data: &'a Value,
    /// Series name.
    pub series: &'a str,
    /// Optional distinct candidate `(model, effort)` setting.
    pub compare: Option<(&'a str, &'a str)>,
    /// Optional procedure note receipt seq for context comparison.
    pub procedure: Option<i64>,
    /// Optional checkpoint receipt seq for context comparison.
    pub checkpoint: Option<i64>,
    /// Optional review/correct receipt seq for repair comparison.
    pub repair: Option<i64>,
}

/// Parameters for [`pilot_enable`].
#[derive(Debug, Clone)]
pub struct PilotEnableRequest<'a> {
    /// Project name.
    pub project: &'a str,
    /// Approving session actor identity.
    pub actor: &'a str,
    /// Optional registered series name.
    pub series: Option<&'a str>,
    /// Optional pairs specification JSON path.
    pub path: Option<&'a Path>,
    /// Expected gate manifest digest.
    pub manifest: &'a str,
    /// Token allowance for the pilot window.
    pub allowance: u64,
    /// Approval reference label.
    pub approval: &'a str,
    /// Sampling percentage (`1..=10`).
    pub percent: u8,
}

/// Parameters for [`pilot_allocate`].
#[derive(Debug, Clone)]
pub struct PilotAllocateRequest<'a> {
    /// Project name.
    pub project: &'a str,
    /// Requesting actor identity.
    pub actor: &'a str,
    /// Stable idempotency request key.
    pub key: &'a str,
    /// Candidate task payload object.
    pub data: &'a Value,
    /// Optional current provider capacity percentage (`> 5` required).
    pub capacity_percent: Option<u8>,
}

/// Parameters for [`pilot_retry`].
#[derive(Debug, Clone)]
pub struct PilotRetryRequest<'a> {
    /// Project name.
    pub project: &'a str,
    /// Requesting actor identity.
    pub actor: &'a str,
    /// Stable idempotency request key.
    pub key: &'a str,
    /// Retry payload object.
    pub data: &'a Value,
    /// Original attempt's `pilot_version`.
    pub original_pilot_version: i64,
    /// Optional current provider capacity percentage (`> 5` required).
    pub capacity_percent: Option<u8>,
}

/// Forecast ledger row joined with observed production outcome when available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForecastRow {
    /// Forecast sequence ID.
    pub forecast: i64,
    /// Task identifier.
    pub task: String,
    /// Stored forecast JSON payload enriched with `actual`, `outcome`, and `matched`.
    pub body: Value,
}

/// Ensures `policy_history`, `forecasts`, and `queue_runs` tables exist.
pub fn ensure_governance_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(GOVERNANCE_SCHEMA_SQL)
        .context("failed to initialize governance tables")
}

/// Returns the deterministic runtime stamp for pilot verification.
pub fn default_runtime_stamp() -> String {
    let raw = format!("longhorizen-store:{}:{POLICY}", env!("CARGO_PKG_VERSION"));
    Sha256Hex::hash_bytes(raw.as_bytes()).to_hex()
}

/// Returns `Some(reason)` if reviewing `target` as `actor` must be held under paired blind rules.
pub(crate) fn review_hold_raw(
    attempts: &[RawAttemptMeta],
    target: &RawAttemptMeta,
    actor: &str,
) -> Option<&'static str> {
    let first = attempts.iter().find(|a| a.task == target.task)?;
    if !first.separate_workers {
        return None;
    }
    if actor.trim().is_empty() {
        return Some("Identify the reviewing session");
    }
    let pair: Vec<&RawAttemptMeta> = attempts
        .iter()
        .filter(|a| {
            a.series == first.series
                && a.objective == first.objective
                && a.extra.get("ref").is_none()
        })
        .collect();
    for a in &pair {
        if a.registrar.as_deref() == Some(actor)
            || a.worker.as_deref() == Some(actor)
            || a.released_workers.iter().any(|w| w == actor)
        {
            return Some("An independent session must review both sides");
        }
    }
    if pair.len() != 2 || !pair.iter().all(|a| a.submission.is_some()) {
        Some("Both workers must submit before blind review")
    } else {
        None
    }
}

fn valid_sha256_hex(s: &str) -> bool {
    Sha256Hex::parse_hex(s).is_ok()
}

fn file_sha256_hex(path: &Path) -> Result<String> {
    if !path.is_file() {
        bail!("select the frozen input file");
    }
    let mut file = File::open(path)
        .with_context(|| format!("failed to open input file {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    Ok(Sha256Hex::from_bytes(arr).to_hex())
}

fn is_known_label(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty() && s != "unknown",
        Some(_) => true,
    }
}

fn changed_retry(history: &[&RawAttemptMeta]) -> bool {
    let Some(first) = history.first() else {
        return false;
    };
    history.iter().skip(1).any(|a| {
        a.model != first.model
            || a.effort != first.effort
            || a.profile != first.profile
            || a.method != first.method
            || a.reuse != first.reuse
    })
}

/// Integer square root (`floor(sqrt(n))`) using binary/Newton iteration (zero floats).
fn isqrt_u128(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let mut x = n;
    let mut y = x.div_ceil(2);
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}

/// Exact integer Wilson-based paired quality interval in basis points (`[-10_000, 10_000]`).
///
/// Mirrors `governance.py:quality_bounds(n, wins, losses)` with `z = 2.2414`.
pub fn quality_bounds_bps(n: u64, wins: u64, losses: u64) -> [i64; 2] {
    if n == 0 {
        return [0, 0];
    }
    let single_bound_bps = |s: u64, positive: bool| -> i128 {
        let nu = u128::from(n);
        let su = u128::from(s.min(n));
        let z = PAIRED_Z_NUM;
        let sc = PAIRED_Z_SCALE;
        let s2 = sc * sc;
        let s3 = s2 * sc;
        let z2 = z * z;
        let rad = 4u128
            .saturating_mul(su)
            .saturating_mul(nu.saturating_sub(su))
            .saturating_mul(s2)
            .saturating_add(nu.saturating_mul(z2));
        let scaled_rad = rad.saturating_mul(s2) / nu;
        let spread = z.saturating_mul(isqrt_u128(scaled_rad));
        let center = 2u128
            .saturating_mul(su)
            .saturating_mul(s3)
            .saturating_add(z2.saturating_mul(sc));
        let den = 2u128.saturating_mul(nu.saturating_mul(s2).saturating_add(z2));
        let num = if positive {
            center.saturating_add(spread)
        } else {
            center.saturating_sub(spread)
        };
        let rounded = num.saturating_add(den / 2) / den;
        i128::try_from(rounded).unwrap_or(i128::MAX)
    };

    let lo = single_bound_bps(wins, false) - single_bound_bps(losses, true);
    let hi = single_bound_bps(wins, true) - single_bound_bps(losses, false);
    [
        i64::try_from(lo).unwrap_or(i64::MIN),
        i64::try_from(hi).unwrap_or(i64::MAX),
    ]
}

fn bps_to_json_decimal4(bps: i64) -> Value {
    let neg = bps < 0;
    let abs = bps.unsigned_abs();
    let whole = abs / 10_000;
    let frac = abs % 10_000;
    let text = if neg {
        format!("-{whole}.{frac:04}")
    } else {
        format!("{whole}.{frac:04}")
    };
    serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text))
}

/// Returns the minimum sample plan matching `governance.py:sample_plan`.
pub fn sample_plan() -> Value {
    let bounds = quality_bounds_bps(u64::try_from(MIN_PAIRS).unwrap_or(30), 0, 0);
    let z2_num = PAIRED_Z_NUM * PAIRED_Z_NUM;
    let z2_den = PAIRED_Z_SCALE * PAIRED_Z_SCALE;
    // PAIRED_Z^2 * (1 / 0.02 - 1) + 1 = PAIRED_Z^2 * 49 + 1
    let threshold = (z2_num * 49) / z2_den + 1;
    json!({
        "minimum_pairs": MIN_PAIRS,
        "minimum_source_groups": 2,
        "quality_margin_bps": QUALITY_MARGIN_BPS,
        "all_ties_lower_at_minimum_bps": bounds[0],
        "all_ties_lower_at_minimum": bps_to_json_decimal4(bounds[0]),
        "all_ties_quality_threshold": threshold,
    })
}

/// Claims a registered separate-worker paired assignment after verifying input SHA-256.
pub fn claim(db: &mut HubDb, req: &ClaimRequest<'_>) -> Result<Value> {
    let actual = file_sha256_hex(req.input_file)?;
    let tx = db.transaction()?;
    let start = db.receipt(req.project, req.ref_seq, &["start"])?;
    let plan = start
        .data
        .as_object()
        .ok_or_else(|| anyhow!("start payload must be an object"))?;
    let separate = plan
        .get("separate_workers")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let series = plan.get("series").and_then(Value::as_str);
    if !separate || series.is_none() {
        bail!("use a registered assignment with separate workers");
    }
    let reg_digest = plan
        .get("input_digest")
        .and_then(Value::as_str)
        .unwrap_or("");
    if actual != reg_digest {
        bail!("the local input differs from the registered input");
    }
    if plan.get("model").and_then(Value::as_str) != Some(req.model)
        || plan.get("effort").and_then(Value::as_str) != Some(req.effort)
        || plan.get("profile").and_then(Value::as_str) != Some(req.profile)
    {
        bail!("the declared setting or profile differs from the assignment");
    }

    let events = db.history(req.project, None, None)?;
    let attempts = project_raw_attempts(&events)?;
    let orig = attempts
        .iter()
        .find(|a| a.attempt == req.ref_seq)
        .ok_or_else(|| anyhow!("assignment {} not found", req.ref_seq))?;
    if orig.state != AttemptState::Working {
        bail!("this assignment has already been submitted");
    }
    if req.actor == start.actor {
        bail!("use a worker session separate from the coordinator");
    }
    if let Some(ref w) = orig.worker
        && w != req.actor
    {
        bail!("another session owns this assignment");
    }
    let plan_obj = plan.get("objective").and_then(Value::as_str);
    let actor_on_other_side = attempts.iter().any(|o| {
        o.series.as_deref() == series
            && o.objective.as_deref() == plan_obj
            && o.attempt != req.ref_seq
            && (o.worker.as_deref() == Some(req.actor)
                || o.released_workers.iter().any(|w| w == req.actor))
    });
    if actor_on_other_side {
        bail!("use a separate worker for each side");
    }
    let replay = orig.claim.is_some();
    if !replay {
        let now_s = OffsetDateTime::now_utc().unix_timestamp();
        let st_s = parse_rfc3339_epoch_secs(&start.received_iso)
            .ok_or_else(|| anyhow!("invalid start timestamp"))?;
        if now_s.saturating_sub(st_s) >= MAX_AGE_SECS {
            bail!("this comparison has expired");
        }
    }

    let mut packet = if plan.get("factor").is_some() {
        context_in_tx(db, req.project, req.ref_seq, false)?
    } else {
        json!({})
    };

    let rec = if let Some(c) = orig.claim {
        c
    } else {
        let rel_id = orig.release.unwrap_or(0);
        let claim_data = json!({
            "ref": req.ref_seq,
            "input_digest": actual,
            "model": req.model,
            "effort": req.effort,
            "profile": req.profile,
        });
        db.append(
            req.project,
            &start.task,
            req.actor,
            &format!("claim/{}/{rel_id}", req.ref_seq),
            "claim",
            &claim_data,
        )?
    };
    tx.commit()?;

    let mut out = json!({
        "receipt": rec,
        "assignment": req.ref_seq,
        "replay": replay,
        "launched": false,
        "acceptance": plan.get("acceptance").cloned().unwrap_or(Value::Null),
        "method": plan.get("method").cloned().unwrap_or(Value::Null),
        "model": req.model,
        "effort": req.effort,
        "profile": req.profile,
    });
    if let (Some(dst), Some(src)) = (out.as_object_mut(), packet.as_object_mut()) {
        for (k, v) in src.iter_mut() {
            dst.insert(k.clone(), std::mem::take(v));
        }
    }
    Ok(out)
}

/// Releases an unused separate-worker claim when no checkpoint or notes were recorded.
pub fn release_unused(
    db: &mut HubDb,
    project: &str,
    actor: &str,
    ref_seq: i64,
    reason: &str,
) -> Result<Value> {
    let tx = db.transaction()?;
    let ev = db.receipt(project, ref_seq, &["claim"])?;
    let events = db.history(project, Some(&ev.task), None)?;
    let attempts = project_raw_attempts(&events)?;
    let cur = attempts
        .last()
        .ok_or_else(|| anyhow!("missing attempt for claim {ref_seq}"))?;
    if ev.actor != actor && cur.registrar.as_deref() != Some(actor) {
        bail!("only the assigned session or coordinator may release unused work");
    }
    if cur.claim != Some(ref_seq) || cur.state != AttemptState::Working {
        bail!("this claim is no longer current");
    }
    if cur.checkpoint.is_some() || !cur.notes.is_empty() {
        bail!("work already recorded; submit the outcome and preserve its costs");
    }
    let rec = db.append(
        project,
        &ev.task,
        actor,
        &format!("release/{ref_seq}"),
        "release",
        &json!({ "ref": ref_seq, "reason": reason }),
    )?;
    tx.commit()?;
    Ok(json!({
        "receipt": rec,
        "assignment": cur.attempt,
        "released": true,
        "launched": false,
    }))
}

fn context_info(
    db: &HubDb,
    project: &str,
    factor: &str,
    source_receipt: i64,
    side: &str,
    rows: &[RawAttemptMeta],
    summary: bool,
) -> Result<Value> {
    let (payload, prov): (Value, i64) = match factor {
        "procedure" => {
            let note_ev = db.receipt(project, source_receipt, &["note"])?;
            let proc_text = note_ev
                .data
                .get("procedure")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("procedure missing on note {source_receipt}"))?;
            let p = if side == "baseline" {
                json!({})
            } else {
                json!({ "procedure": proc_text })
            };
            (p, source_receipt)
        }
        "repair" => {
            let failed = rows
                .iter()
                .find(|a| a.review == Some(source_receipt))
                .ok_or_else(|| anyhow!("review {source_receipt} not found"))?;
            let defect_ok = failed.defect.as_deref().is_some_and(|d| {
                d.starts_with("reasoning:")
                    || d.starts_with("execution:")
                    || d.starts_with("context:")
            });
            let ev_len = failed
                .evidence
                .as_deref()
                .map_or(usize::MAX, |e| e.chars().count());
            if failed.verdict != Some(Verdict::Fail)
                || failed.critical.unwrap_or(false)
                || failed.reopened.unwrap_or(false)
                || !defect_ok
                || ev_len > 400
            {
                bail!(
                    "use a current, noncritical failure with a specific, concise reviewed diagnosis"
                );
            }
            let mut m = Map::new();
            m.insert(
                "failed_response".to_string(),
                json!(failed.result.as_deref().unwrap_or("")),
            );
            if side == "candidate" {
                m.insert(
                    "diagnosis".to_string(),
                    json!(failed.evidence.as_deref().unwrap_or("")),
                );
            }
            (Value::Object(m), source_receipt)
        }
        "checkpoint" => {
            let stop = db.receipt(project, source_receipt, &["checkpoint"])?;
            let p = if side == "baseline" {
                let hist = db.history(
                    project,
                    Some(&stop.task),
                    Some(source_receipt.saturating_sub(1)),
                )?;
                let fields = [
                    "method",
                    "acceptance",
                    "feedback",
                    "result",
                    "observation",
                    "evidence",
                    "progress",
                    "constraints",
                    "next_step",
                ];
                let items: Vec<Value> = hist
                    .into_iter()
                    .map(|e| {
                        let mut m = Map::new();
                        if let Some(obj) = e.data.as_object() {
                            for f in fields {
                                if let Some(v) =
                                    obj.get(f).filter(|x| !x.is_null() && **x != json!(""))
                                {
                                    m.insert(f.to_string(), v.clone());
                                }
                            }
                        }
                        Value::Object(m)
                    })
                    .collect();
                Value::Array(items)
            } else {
                let mut m = Map::new();
                for f in ["progress", "constraints", "next_step"] {
                    m.insert(
                        f.to_string(),
                        stop.data.get(f).cloned().unwrap_or(Value::Null),
                    );
                }
                Value::Object(m)
            };
            (p, source_receipt)
        }
        other => bail!("unsupported context factor '{other}'"),
    };

    let is_empty_obj = payload.as_object().is_some_and(Map::is_empty);
    let enc = if is_empty_obj {
        String::new()
    } else {
        canonical_py_json(&payload).map_err(|e| anyhow!("context encoding failed: {e}"))?
    };
    let digest = Sha256Hex::hash_bytes(enc.as_bytes()).to_hex();
    let mut out = json!({
        "context_bytes": enc.len(),
        "context_digest": digest,
        "provenance": prov,
    });
    if !summary && let Some(m) = out.as_object_mut() {
        m.insert("context".to_string(), payload);
    }
    Ok(out)
}

fn context_in_tx(db: &HubDb, project: &str, ref_seq: i64, summary: bool) -> Result<Value> {
    let src = db.receipt(project, ref_seq, &["start", "checkpoint"])?;
    if src.kind == "checkpoint" {
        if !summary {
            bail!("use --summary to compare checkpoint size before enrollment");
        }
        let base = context_info(db, project, "checkpoint", ref_seq, "baseline", &[], true)?;
        let cand = context_info(db, project, "checkpoint", ref_seq, "candidate", &[], true)?;
        let hb = i64::try_from(
            base.get("context_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )
        .unwrap_or(i64::MAX);
        let cb = i64::try_from(
            cand.get("context_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )
        .unwrap_or(i64::MAX);
        return Ok(json!({
            "checkpoint": ref_seq,
            "history_bytes": hb,
            "checkpoint_bytes": cb,
            "change_bytes": cb.saturating_sub(hb),
            "measured_fidelity": Value::Null,
        }));
    }
    let plan = src
        .data
        .as_object()
        .ok_or_else(|| anyhow!("start payload must be an object"))?;
    let factor = plan
        .get("factor")
        .and_then(Value::as_str)
        .filter(|f| matches!(*f, "procedure" | "checkpoint" | "repair"))
        .ok_or_else(|| anyhow!("expected an assignment comparing context"))?;
    let source_receipt = plan
        .get("source_receipt")
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow!("missing source_receipt"))?;
    let side = plan
        .get("side")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing side"))?;
    let events = db.history(project, None, None)?;
    let rows = project_raw_attempts(&events)?;
    let cur = context_info(db, project, factor, source_receipt, side, &rows, summary)?;
    if cur.get("provenance") != plan.get("provenance")
        || cur.get("context_digest") != plan.get("context_digest")
    {
        bail!("source review changed after enrollment");
    }
    Ok(cur)
}

/// Inspects the context payload or byte-size delta for a context-comparison assignment or checkpoint.
pub fn context(db: &HubDb, project: &str, ref_seq: i64, summary: bool) -> Result<Value> {
    context_in_tx(db, project, ref_seq, summary)
}

/// Registers a paired evaluation series (`baseline` + `candidate`) matching `governance.py:register`.
pub fn register_pair(db: &mut HubDb, req: &RegisterPairRequest<'_>) -> Result<Value> {
    let mode_count = usize::from(req.compare.is_some())
        + usize::from(req.procedure.is_some())
        + usize::from(req.checkpoint.is_some())
        + usize::from(req.repair.is_some());
    if req.series.trim().is_empty() || mode_count != 1 {
        bail!("use --series with exactly one comparison");
    }
    let data = req
        .data
        .as_object()
        .ok_or_else(|| anyhow!("registration data must be a JSON object"))?;
    if data.get("risk").and_then(Value::as_str) != Some("low") {
        bail!("declare a low-risk class, profile, objective, source group and both settings");
    }
    for f in SCOPE_FIELDS
        .iter()
        .chain(["objective", "source_group", "model", "effort"].iter())
    {
        if !is_known_label(data.get(*f)) {
            bail!("missing or unknown required field '{f}'");
        }
    }
    let input_digest = data
        .get("input_digest")
        .and_then(Value::as_str)
        .filter(|s| valid_sha256_hex(s))
        .ok_or_else(|| anyhow!("supply the lowercase SHA-256 of the frozen inputs"))?;
    let base_model = data
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let base_effort = data
        .get("effort")
        .and_then(Value::as_str)
        .unwrap_or("unknown");

    let factor = if req.procedure.is_some() {
        "procedure"
    } else if req.checkpoint.is_some() {
        "checkpoint"
    } else if req.repair.is_some() {
        "repair"
    } else {
        "setting"
    };

    let (cand_model, cand_effort) = match req.compare {
        Some((cm, ce)) => {
            if cm == "unknown" || ce == "unknown" || (cm == base_model && ce == base_effort) {
                bail!("compare two distinct known settings");
            }
            (cm, ce)
        }
        None => {
            if data.get("reuse").is_some_and(|v| !v.is_null()) {
                bail!("keep additional procedures out of a context comparison");
            }
            (base_model, base_effort)
        }
    };

    let task_base = data
        .get("task")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing task name"))?;
    let mut tags: BTreeSet<String> = data
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    tags.insert("holdout".to_string());

    let mut base_map = data.clone();
    base_map.insert(
        "tags".to_string(),
        Value::Array(tags.into_iter().map(Value::String).collect()),
    );
    base_map.insert("series".to_string(), Value::String(req.series.to_string()));
    let source_receipt = req.procedure.or(req.checkpoint).or(req.repair);
    if let Some(sr) = source_receipt {
        base_map.insert("factor".to_string(), Value::String(factor.to_string()));
        base_map.insert("source_receipt".to_string(), json!(sr));
    }

    let mut baseline_plan = base_map.clone();
    baseline_plan.insert(
        "task".to_string(),
        Value::String(format!("{task_base}/baseline")),
    );
    let mut candidate_plan = base_map.clone();
    candidate_plan.insert(
        "task".to_string(),
        Value::String(format!("{task_base}/candidate")),
    );
    candidate_plan.insert("model".to_string(), Value::String(cand_model.to_string()));
    candidate_plan.insert("effort".to_string(), Value::String(cand_effort.to_string()));

    let digest_hash = Sha256Hex::hash_bytes(input_digest.as_bytes());
    let flip = (digest_hash.as_bytes()[31] & 1) == 1;
    let order: [&str; 2] = if flip {
        ["candidate", "baseline"]
    } else {
        ["baseline", "candidate"]
    };

    let tx = db.transaction()?;
    let events = db.history(req.project, None, None)?;
    let rows = project_raw_attempts(&events)?;
    let mut existing: BTreeMap<String, &RawAttemptMeta> = BTreeMap::new();
    let bt = format!("{task_base}/baseline");
    let ct = format!("{task_base}/candidate");
    for a in &rows {
        if a.task == bt || a.task == ct {
            existing.insert(a.task.clone(), a);
        }
    }

    let mut source_task: Option<String> = None;
    if let Some(sr) = req.checkpoint.or(req.repair) {
        let kinds: &[&str] = if req.checkpoint.is_some() {
            &["checkpoint"]
        } else {
            &["review", "correct"]
        };
        let src_ev = db.receipt(req.project, sr, kinds)?;
        source_task = Some(src_ev.task.clone());
        let orig: Vec<&RawAttemptMeta> = rows.iter().filter(|a| a.task == src_ev.task).collect();
        let src = orig.first().ok_or_else(|| anyhow!("source task missing"))?;
        if src.cohort != Cohort::Live
            || src.factor.is_some()
            || src.risk != "low"
            || src.objective.as_deref() != base_map.get("objective").and_then(Value::as_str)
            || src.source_group.as_deref() != base_map.get("source_group").and_then(Value::as_str)
            || Some(src.role.as_str()) != base_map.get("role").and_then(Value::as_str)
            || src.input_digest.as_deref() != Some(input_digest)
        {
            bail!("keep the low-risk source objective, input digest, source group and role");
        }
        if req.repair.is_some() {
            let last = orig.last().ok_or_else(|| anyhow!("source task missing"))?;
            if last.review != Some(sr)
                || src.acceptance.as_deref() != base_map.get("acceptance").and_then(Value::as_str)
            {
                bail!("use the latest reviewed failure and its original class and rubric");
            }
            if orig.iter().all(|a| a.tokens.is_some()) {
                let ot: u64 = orig.iter().filter_map(|a| a.tokens).sum();
                baseline_plan.insert("original_tokens".to_string(), json!(ot));
                candidate_plan.insert("original_tokens".to_string(), json!(ot));
            }
        }
    }

    let now_s = OffsetDateTime::now_utc().unix_timestamp();
    let sep_new = base_map
        .get("separate_workers")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let base_obj = base_map.get("objective").and_then(Value::as_str);
    let base_sg = base_map.get("source_group").and_then(Value::as_str);

    for a in &rows {
        if a.cohort != Cohort::Live || a.extra.get("ref").is_some() {
            continue;
        }
        let age =
            parse_rfc3339_epoch_secs(&a.started).map_or(i64::MAX, |s| now_s.saturating_sub(s));
        if a.series.as_deref() == Some(req.series) {
            let expected_plan = if a.side.as_deref() == Some("candidate") {
                &candidate_plan
            } else {
                &baseline_plan
            };
            let exp_m = expected_plan
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("");
            let exp_e = expected_plan
                .get("effort")
                .and_then(Value::as_str)
                .unwrap_or("");
            if a.model != exp_m
                || a.effort != exp_e
                || a.factor.as_deref().unwrap_or("setting") != factor
                || a.separate_workers != sep_new
                || (req.procedure.is_some() && a.source_receipt != req.procedure)
            {
                bail!("a series fixes the task class, methods, profile and settings");
            }
            if existing.is_empty() && age >= MAX_AGE_SECS {
                bail!("this series has expired; start a fresh comparison");
            }
        }
        if existing.contains_key(&a.task) || source_task.as_deref() == Some(a.task.as_str()) {
            continue;
        }
        if a.objective.as_deref() == base_obj || a.input_digest.as_deref() == Some(input_digest) {
            bail!("use a distinct objective and frozen input; resume the existing pair");
        }
        if matches!(factor, "setting" | "procedure")
            && !a.tags.iter().any(|t| t == "holdout")
            && a.source_group.as_deref() == base_sg
        {
            bail!("source group already in training");
        }
    }

    let mut assignments = Map::new();
    for side in order {
        let mut plan = if side == "baseline" {
            baseline_plan.clone()
        } else {
            candidate_plan.clone()
        };
        let other_setting = if side == "baseline" {
            json!([cand_model, cand_effort])
        } else {
            json!([base_model, base_effort])
        };
        plan.insert("side".to_string(), Value::String(side.to_string()));
        plan.insert("paired_setting".to_string(), other_setting);
        if let Some(sr) = source_receipt {
            let ctx = context_info(db, req.project, factor, sr, side, &rows, true)?;
            if let Some(cobj) = ctx.as_object() {
                for (k, v) in cobj {
                    plan.insert(k.clone(), v.clone());
                }
            }
        }
        let task_key = plan
            .get("task")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let m_val = plan
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let e_val = plan
            .get("effort")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let rec = db.record(
            req.project,
            req.actor,
            &format!("{}/{side}", req.key),
            "start",
            &Value::Object(plan),
        )?;
        let cur_state = existing
            .get(&task_key)
            .map_or("working", |a| a.state.as_str());
        let mut side_out = json!({
            "receipt": rec,
            "task": task_key,
            "setting": [m_val, e_val],
            "state": cur_state,
        });
        if sep_new && let Some(m) = side_out.as_object_mut() {
            let claimed = existing.get(&task_key).is_some_and(|a| a.claim.is_some());
            m.insert("claimed".to_string(), json!(claimed));
        }
        assignments.insert(side.to_string(), side_out);
    }

    let is_replay = !existing.is_empty();
    tx.commit()?;
    Ok(json!({
        "series": req.series,
        "replay": is_replay,
        "assignments": assignments,
        "suggested_order": if is_replay { Vec::<&str>::new() } else { order.to_vec() },
        "launched": false,
    }))
}

/// Summarizes a paired evaluation series using exact integer totals.
pub fn series_summary(events: &[EventRecord], name: &str) -> Result<Value> {
    let raw = project_raw_attempts(events)?;
    let mut by_task: BTreeMap<String, Vec<&RawAttemptMeta>> = BTreeMap::new();
    for a in &raw {
        if matches!(a.cohort, Cohort::Live | Cohort::Production) {
            by_task.entry(a.task.clone()).or_default().push(a);
        }
    }
    let mut groups: BTreeMap<String, BTreeMap<String, Vec<&RawAttemptMeta>>> = BTreeMap::new();
    for h in by_task.into_values() {
        if let Some(first) = h.first()
            && first.series.as_deref() == Some(name)
            && let (Some(obj), Some(side)) = (first.objective.as_ref(), first.side.as_ref())
        {
            groups
                .entry(obj.clone())
                .or_default()
                .insert(side.clone(), h);
        }
    }
    if groups.is_empty()
        || !groups
            .values()
            .all(|g| g.contains_key("baseline") && g.contains_key("candidate"))
    {
        bail!("series absent or missing an assignment");
    }

    let ready: Vec<&BTreeMap<String, Vec<&RawAttemptMeta>>> = groups
        .values()
        .filter(|g| {
            g.values().all(|h| {
                h.last()
                    .and_then(|a| a.verdict)
                    .is_some_and(Verdict::is_scored)
                    && h.iter().all(|a| a.state == AttemptState::Reviewed)
            })
        })
        .collect();

    let changed = groups
        .values()
        .filter(|g| g.values().any(|h| changed_retry(h)))
        .count();

    let start_meta = groups
        .values()
        .next()
        .and_then(|g| g.get("baseline"))
        .and_then(|h| h.first())
        .ok_or_else(|| anyhow!("series missing baseline"))?;
    let factor = start_meta.factor.as_deref().unwrap_or("setting");

    let mut sides_out = Map::new();
    for side in SIDES {
        let hs: Vec<&Vec<&RawAttemptMeta>> = ready.iter().filter_map(|g| g.get(side)).collect();
        let atts: Vec<&RawAttemptMeta> = hs.iter().flat_map(|h| h.iter().copied()).collect();
        let wins = hs
            .iter()
            .filter(|h| h.last().is_some_and(|a| a.is_accepted()))
            .count();
        let tok: Option<u64> = if !atts.is_empty() && atts.iter().all(|a| a.tokens.is_some()) {
            Some(atts.iter().filter_map(|a| a.tokens).sum())
        } else {
            None
        };
        let orig: Option<u64> = if factor == "repair" {
            let firsts: Vec<&RawAttemptMeta> =
                hs.iter().filter_map(|h| h.first().copied()).collect();
            if !firsts.is_empty() && firsts.iter().all(|a| a.original_tokens.is_some()) {
                Some(firsts.iter().filter_map(|a| a.original_tokens).sum())
            } else {
                None
            }
        } else {
            Some(0)
        };
        let whole_path = match (orig, tok) {
            (Some(o), Some(t)) => o.checked_add(t),
            _ => None,
        };
        let tpa = if wins > 0 && changed == 0 && ready.len() == groups.len() {
            whole_path.and_then(|c| (c > 0).then_some(c / u64::try_from(wins).unwrap_or(1)))
        } else {
            None
        };
        let fresh_sum: Option<u64> = if !atts.is_empty() && atts.iter().all(|a| a.fresh.is_some()) {
            Some(atts.iter().filter_map(|a| a.fresh).sum())
        } else {
            None
        };
        let ctx_bytes: Option<u64> = {
            let firsts: Vec<&RawAttemptMeta> =
                hs.iter().filter_map(|h| h.first().copied()).collect();
            if !firsts.is_empty() && firsts.iter().all(|a| a.context_bytes.is_some()) {
                Some(firsts.iter().filter_map(|a| a.context_bytes).sum())
            } else {
                None
            }
        };
        let mut s_obj = json!({
            "accepted": wins,
            "attempts": atts.len(),
            "tokens": tok,
            "original_tokens": orig,
            "whole_path_tokens": whole_path,
            "tokens_per_accept": tpa,
            "context_bytes": ctx_bytes,
            "fresh": fresh_sum,
        });
        if start_meta.separate_workers
            && let Some(m) = s_obj.as_object_mut()
        {
            let reg: Vec<&RawAttemptMeta> = groups
                .values()
                .filter_map(|g| g.get(side).and_then(|h| h.first().copied()))
                .collect();
            let awaiting = reg.iter().filter(|a| a.claim.is_none()).count();
            let returned: usize = reg.iter().map(|a| a.released_workers.len()).sum();
            let timed_rev = atts.iter().filter(|a| a.review_timer.is_some()).count();
            m.insert("awaiting_pickup".to_string(), json!(awaiting));
            m.insert("returned_unused".to_string(), json!(returned));
            m.insert("timed_reviews".to_string(), json!(timed_rev));
        }
        sides_out.insert(side.to_string(), s_obj);
    }

    let mut rescues = 0usize;
    let mut regressions = 0usize;
    for r in &ready {
        let b_acc = r
            .get("baseline")
            .and_then(|h| h.last())
            .is_some_and(|a| a.is_accepted());
        let c_acc = r
            .get("candidate")
            .and_then(|h| h.last())
            .is_some_and(|a| a.is_accepted());
        if !b_acc && c_acc {
            rescues += 1;
        } else if b_acc && !c_acc {
            regressions += 1;
        }
    }

    let source_groups: BTreeSet<&str> = groups
        .values()
        .filter_map(|g| {
            g.get("baseline")
                .and_then(|h| h.first())
                .and_then(|a| a.source_group.as_deref())
        })
        .collect();

    Ok(json!({
        "series": name,
        "factor": factor,
        "role": start_meta.role,
        "objectives": groups.len(),
        "complete": ready.len(),
        "unfinished": groups.len().saturating_sub(ready.len()),
        "source_groups": source_groups.len(),
        "changed_retry_pairs": changed,
        "rescues": if changed > 0 { Value::Null } else { json!(rescues) },
        "regressions": if changed > 0 { Value::Null } else { json!(regressions) },
        "through": events.last().map_or(0, |e| e.seq.get()),
        "sides": sides_out,
    }))
}

/// Builds or loads the pairs specification JSON for [`compare_gate_db`] and [`pilot_enable`].
pub fn spec_for(
    events: &[EventRecord],
    series: Option<&str>,
    path: Option<&Path>,
) -> Result<Value> {
    if path.is_some() == series.is_some() {
        bail!("choose a pairs file or --series NAME");
    }
    if let Some(p) = path {
        let text = fs::read_to_string(p)
            .with_context(|| format!("failed to read pairs spec {}", p.display()))?;
        let stripped = text.strip_prefix('\u{feff}').unwrap_or(&text);
        return serde_json::from_str(stripped).context("invalid JSON in pairs spec");
    }
    let series_name = series.unwrap_or("");
    let raw = project_raw_attempts(events)?;
    let mut by_task: BTreeMap<String, Vec<&RawAttemptMeta>> = BTreeMap::new();
    for a in &raw {
        if matches!(a.cohort, Cohort::Live | Cohort::Production) {
            by_task.entry(a.task.clone()).or_default().push(a);
        }
    }
    let mut groups: BTreeMap<String, BTreeMap<String, Vec<&RawAttemptMeta>>> = BTreeMap::new();
    for h in by_task.into_values() {
        if let Some(first) = h.first()
            && first.series.as_deref() == Some(series_name)
        {
            if first.factor.is_some() {
                bail!("use series for a context experiment; only worker pairs can enter a pilot");
            }
            if let (Some(obj), Some(side)) = (first.objective.as_ref(), first.side.as_ref()) {
                groups
                    .entry(obj.clone())
                    .or_default()
                    .insert(side.clone(), h);
            }
        }
    }
    if groups.is_empty() {
        bail!("no registered objectives in series '{series_name}'");
    }
    let mut pairs = Vec::new();
    for sides in groups.values() {
        let (Some(bh), Some(ch)) = (sides.get("baseline"), sides.get("candidate")) else {
            bail!("registered pair incomplete");
        };
        let mut any_true = false;
        let mut any_none = false;
        for a in bh.iter().chain(ch.iter()) {
            match a.critical {
                Some(true) => any_true = true,
                None => any_none = true,
                Some(false) => {}
            }
        }
        let critical = if any_true {
            json!(true)
        } else if any_none {
            Value::Null
        } else {
            json!(false)
        };
        let group = bh[0].source_group.clone().unwrap_or_default();
        pairs.push(json!({
            "group": group,
            "critical": critical,
            "baseline": bh[0].task,
            "candidate": ch[0].task,
        }));
    }
    Ok(json!({
        "series": series_name,
        "pairs": pairs,
    }))
}

/// Evaluates the promotion gate against SQLite events and a pairs specification.
pub fn compare_gate_db(db: &HubDb, project: &str, spec: &Value) -> Result<Value> {
    let events = db.history(project, None, None)?;
    compare_gate_events(&events, spec)
}

fn compare_gate_events(events: &[EventRecord], spec: &Value) -> Result<Value> {
    let spec_obj = spec
        .as_object()
        .ok_or_else(|| anyhow!("expected pairs specification object"))?;
    let pairs = spec_obj
        .get("pairs")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| anyhow!("expected a nonempty list of objective pairs"))?;
    let series = spec_obj.get("series").and_then(Value::as_str);

    let raw = project_raw_attempts(events)?;
    let mut groups: BTreeMap<String, Vec<&RawAttemptMeta>> = BTreeMap::new();
    for a in &raw {
        if a.cohort == Cohort::Live {
            groups.entry(a.task.clone()).or_default().push(a);
        }
    }

    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut inputs: BTreeSet<String> = BTreeSet::new();
    let mut sources: BTreeSet<String> = BTreeSet::new();
    let mut digests: BTreeSet<String> = BTreeSet::new();
    let mut settings: BTreeSet<String> = BTreeSet::new();
    let mut reasons: BTreeSet<&str> = BTreeSet::new();
    let mut obs: Vec<((u64, u64), (u64, u64))> = Vec::new();
    let mut earliest_start: Option<i64> = None;
    let mut missing_ass = 0usize;
    let mut unfinished = 0usize;
    let mut handoffs = 0usize;
    let mut changed = 0usize;
    let now_s = OffsetDateTime::now_utc().unix_timestamp();

    let mut scope_json: Option<Value> = None;
    let mut baseline_setting: Option<[String; 2]> = None;
    let mut candidate_setting: Option<[String; 2]> = None;

    for pair in pairs {
        let p_obj = pair
            .as_object()
            .ok_or_else(|| anyhow!("each pair must be an object"))?;
        let sg = p_obj
            .get("group")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow!("each pair needs a source group"))?;
        sources.insert(sg.to_string());
        let b_name = p_obj
            .get("baseline")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("pair missing baseline task"))?;
        let c_name = p_obj
            .get("candidate")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("pair missing candidate task"))?;
        if !seen.insert(b_name.to_string()) || !seen.insert(c_name.to_string()) {
            bail!("a pair needs two unique recorded live tasks");
        }
        let bh = groups
            .get(b_name)
            .ok_or_else(|| anyhow!("baseline task '{b_name}' not found"))?;
        let ch = groups
            .get(c_name)
            .ok_or_else(|| anyhow!("candidate task '{c_name}' not found"))?;
        let left = bh[0];
        let right = ch[0];

        if left.separate_workers || right.separate_workers {
            let wks: BTreeSet<Option<&str>> = [left.worker.as_deref(), right.worker.as_deref()]
                .into_iter()
                .collect();
            let valid_wks = wks.len() == 2
                && !wks.contains(&None)
                && left.claim.is_some()
                && right.claim.is_some()
                && left.separate_workers
                && right.separate_workers;
            let mut blocked: BTreeSet<&str> = BTreeSet::new();
            for a in [left, right] {
                if let Some(w) = a.worker.as_deref() {
                    blocked.insert(w);
                }
                if let Some(r) = a.registrar.as_deref() {
                    blocked.insert(r);
                }
                for rw in &a.released_workers {
                    blocked.insert(rw.as_str());
                }
            }
            let bad_rev = bh
                .iter()
                .chain(ch.iter())
                .any(|a| a.reviewer.as_deref().is_some_and(|rv| blocked.contains(rv)));
            if !valid_wks || bad_rev {
                reasons.insert("require two claimed sessions and independent review");
            } else {
                handoffs += 1;
            }
        }

        let Some(ref obj_id) = left.objective else {
            bail!("pair the same declared objective");
        };
        if left.objective != right.objective || !inputs.insert(obj_id.clone()) {
            bail!("pair the same unique declared objective");
        }
        if left.acceptance != right.acceptance {
            bail!("pairs must share acceptance criteria");
        }

        if left.series.as_deref() != series
            || right.series.as_deref() != series
            || (series.is_some()
                && (left.side.as_deref() != Some("baseline")
                    || right.side.as_deref() != Some("candidate")))
        {
            reasons.insert("use the registered series and original settings");
        }
        if bh.iter().chain(ch.iter()).any(|a| a.critical.is_none()) {
            missing_ass += 1;
            reasons.insert("explicit independent critical assessment required");
        }
        if !left.is_holdout() || !right.is_holdout() || left.risk != "low" || right.risk != "low" {
            reasons.insert("require predeclared low-risk holdouts");
        }
        if bh
            .iter()
            .chain(ch.iter())
            .any(|a| a.critical == Some(true) || a.reopened == Some(true))
            || p_obj.get("critical").and_then(Value::as_bool) != Some(false)
        {
            reasons.insert("critical regression or missing assessment");
        }
        if sg == "unknown"
            || left.source_group.as_deref() != Some(sg)
            || right.source_group.as_deref() != Some(sg)
        {
            reasons.insert("unverified source groups");
        }

        for a in [left, right] {
            if let Some(st) = parse_rfc3339_epoch_secs(&a.started) {
                earliest_start = Some(earliest_start.map_or(st, |cur| cur.min(st)));
                let age = now_s.saturating_sub(st);
                if !(0..MAX_AGE_SECS).contains(&age) {
                    reasons.insert("stale or future comparison");
                }
            } else {
                reasons.insert("stale or future comparison");
            }
        }

        let valid_dig = left.input_digest.as_deref().is_some_and(valid_sha256_hex)
            && left.input_digest == right.input_digest;
        if !valid_dig
            || left
                .input_digest
                .as_ref()
                .is_none_or(|d| !digests.insert(d.clone()))
        {
            reasons.insert("need distinct matched input digests");
        }

        let drift = changed_retry(bh) || changed_retry(ch);
        if drift {
            changed += 1;
            reasons.insert("retry changed a registered setting, method or procedure");
        }
        if bh
            .iter()
            .chain(ch.iter())
            .any(|a| a.fresh.is_none() || a.review_seconds_val.is_none())
        {
            reasons.insert("incomplete fresh input or review effort");
        }

        let sk = format!(
            "{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}",
            left.family,
            left.complexity,
            left.difficulty,
            left.operation.as_deref().unwrap_or("unknown"),
            left.role,
            left.sources,
            left.profile,
            left.model,
            left.effort,
            right.model,
            right.effort
        );
        if settings.insert(sk) && settings.len() == 1 {
            let mut sm = Map::new();
            for f in SCOPE_FIELDS {
                if let Some(v) = left.extra.get(*f) {
                    sm.insert((*f).to_string(), v.clone());
                }
            }
            for f in CONTEXT_FIELDS {
                if let Some(v) = left.extra.get(*f) {
                    sm.insert((*f).to_string(), v.clone());
                }
            }
            if let Some(r) = left.reuse {
                sm.insert("reuse".to_string(), json!(r));
            }
            scope_json = Some(Value::Object(sm));
            baseline_setting = Some([left.model.clone(), left.effort.clone()]);
            candidate_setting = Some([right.model.clone(), right.effort.clone()]);
        }

        let incomplete = bh.iter().chain(ch.iter()).any(|a| {
            a.tokens.is_none() || a.seconds_val.is_none() || a.state != AttemptState::Reviewed
        });
        if incomplete {
            reasons.insert("incomplete usage or reviews");
            unfinished += 1;
        } else if bh
            .last()
            .is_some_and(|a| a.verdict == Some(Verdict::Environment))
            || ch
                .last()
                .is_some_and(|a| a.verdict == Some(Verdict::Environment))
        {
            reasons.insert("unresolved environment");
            unfinished += 1;
        } else if !drift {
            let b_acc = u64::from(bh.last().is_some_and(|a| a.is_accepted()));
            let c_acc = u64::from(ch.last().is_some_and(|a| a.is_accepted()));
            let b_tok: u64 = bh.iter().filter_map(|a| a.tokens).sum();
            let c_tok: u64 = ch.iter().filter_map(|a| a.tokens).sum();
            obs.push(((b_acc, b_tok), (c_acc, c_tok)));
        }
    }

    if settings.len() != 1 {
        reasons.insert("mixed classes or worker pairs");
    }
    if baseline_setting == candidate_setting && baseline_setting.is_some() {
        reasons.insert("no distinct routing change");
    }
    if sources.len() < 2 || obs.len() < MIN_PAIRS {
        reasons.insert("need 30 complete paired objectives across two source groups");
    }

    let mut peak_tokens = 0u64;
    let mut b_acc_sum = 0u64;
    let mut c_acc_sum = 0u64;
    let mut b_tok_sum = 0u64;
    let mut c_tok_sum = 0u64;
    let mut wins = 0u64;
    let mut losses = 0u64;
    for &((ba, bt), (ca, ct)) in &obs {
        peak_tokens = peak_tokens.max(bt).max(ct);
        b_acc_sum = b_acc_sum.saturating_add(ba);
        c_acc_sum = c_acc_sum.saturating_add(ca);
        b_tok_sum = b_tok_sum.saturating_add(bt);
        c_tok_sum = c_tok_sum.saturating_add(ct);
        if ca > ba {
            wins += 1;
        } else if ca < ba {
            losses += 1;
        }
    }
    let n = u64::try_from(obs.len()).unwrap_or(0);
    let q_bounds = quality_bounds_bps(n, wins, losses);
    if !obs.is_empty() && q_bounds[0] <= -QUALITY_MARGIN_BPS {
        reasons.insert("quality advantage or noninferiority uncertain");
    }

    // Exact 10% saving check: 1 - (c1 * x) / (c0 * y) >= 1/10  <=>  10 * c1 * x <= 9 * c0 * y
    let saving_bps: Option<i64> = if b_acc_sum > 0 && c_acc_sum > 0 && b_tok_sum > 0 {
        let lhs = u128::from(c_tok_sum).saturating_mul(u128::from(b_acc_sum));
        let rhs = u128::from(b_tok_sum).saturating_mul(u128::from(c_acc_sum));
        let ratio_bps = (lhs.saturating_mul(10_000)) / rhs;
        let sb = i128::from(10_000i64) - i128::try_from(ratio_bps).unwrap_or(i128::MAX);
        if 10u128.saturating_mul(lhs) > 9u128.saturating_mul(rhs) {
            reasons.insert("less than 10 percent measured saving or no passes");
        }
        i64::try_from(sb).ok()
    } else {
        reasons.insert("less than 10 percent measured saving or no passes");
        None
    };

    let through = events.last().map_or(0, |e| e.seq.get());
    let runtime = default_runtime_stamp();
    let seen_events: Vec<Value> = events
        .iter()
        .filter(|e| seen.contains(&e.task))
        .map(|e| {
            json!({
                "seq": e.seq.get(),
                "task": e.task,
                "kind": e.kind,
                "data": e.data,
            })
        })
        .collect();
    let manifest = digest_value(&json!([POLICY, runtime, through, spec, seen_events]))
        .map_err(|e| anyhow!("manifest digest failed: {e}"))?
        .to_hex();

    let expires_iso = earliest_start
        .and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok())
        .map(|dt| dt + Duration::seconds(MAX_AGE_SECS))
        .and_then(|dt| dt.format(&Rfc3339).ok())
        .unwrap_or_default();

    let holds: Vec<String> = reasons.into_iter().map(ToString::to_string).collect();
    let mut out = json!({
        "policy": POLICY,
        "through": through,
        "registered_pairs": pairs.len(),
        "complete_pairs": obs.len(),
        "unfinished_pairs": unfinished,
        "separately_claimed_pairs": handoffs,
        "changed_retry_pairs": changed,
        "missing_assessment": missing_ass,
        "minimum_more_pairs": MIN_PAIRS.saturating_sub(obs.len()),
        "sample_plan": sample_plan(),
        "runtime": runtime,
        "evidence_expires": expires_iso,
        "source_groups": sources.len(),
        "eligible_for_review": holds.is_empty(),
        "holds": holds,
        "manifest": manifest,
    });
    if let Some(m) = out.as_object_mut() {
        if let Some(sc) = scope_json {
            m.insert("scope".to_string(), sc);
        }
        if let Some(b) = baseline_setting {
            m.insert("baseline".to_string(), json!(b));
        }
        if let Some(c) = candidate_setting {
            m.insert("candidate".to_string(), json!(c));
        }
        if !obs.is_empty() {
            m.insert("rescues".to_string(), json!(wins));
            m.insert("regressions".to_string(), json!(losses));
            m.insert(
                "ties".to_string(),
                json!(n.saturating_sub(wins).saturating_sub(losses)),
            );
            m.insert("peak_tokens".to_string(), json!(peak_tokens));
            m.insert("accepted".to_string(), json!([b_acc_sum, c_acc_sum]));
            m.insert(
                "estimated_quality_interval".to_string(),
                json!([
                    bps_to_json_decimal4(q_bounds[0]),
                    bps_to_json_decimal4(q_bounds[1])
                ]),
            );
            if let Some(sb) = saving_bps {
                m.insert("saving_bps".to_string(), json!(sb));
            }
        }
    }
    Ok(out)
}

/// Runs a chronological zero-float backtest over `project` events matching `governance.py:replay`.
pub fn backtest_db(db: &HubDb, project: &str) -> Result<Value> {
    let events = db.history(project, None, None)?;
    let attempts = project_attempts(&events).map_err(|e| anyhow!("{e}"))?;
    let mut att_by_seq: BTreeMap<i64, &longhorizen_core::ledger::Attempt> = BTreeMap::new();
    for a in &attempts {
        att_by_seq.insert(a.attempt.get(), a);
    }

    let mut prefix: Vec<EventRecord> = Vec::new();
    let mut abstain = 0usize;
    let mut different = 0usize;
    let mut pending = 0usize;
    let mut starts = 0usize;
    let mut by_family: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();

    for ev in &events {
        if ev.kind == "start" {
            let is_call = ev
                .data
                .get("call")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            let is_hold = ev
                .data
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|t| t.as_str() == Some("holdout")));
            if !is_call && !is_hold {
                starts += 1;
                let now_s = parse_rfc3339_epoch_secs(&ev.received_iso).unwrap_or(0);
                let prev_atts = project_attempts(&prefix).unwrap_or_default();
                let mut grouped: BTreeMap<String, Vec<longhorizen_core::ledger::Attempt>> =
                    BTreeMap::new();
                for pa in prev_atts {
                    if matches!(pa.cohort, Cohort::Live | Cohort::Production)
                        && !longhorizen_core::ledger::is_holdout(&pa)
                    {
                        grouped.entry(pa.task.clone()).or_default().push(pa);
                    }
                }
                let fam = ev
                    .data
                    .get("family")
                    .and_then(Value::as_str)
                    .unwrap_or("general");
                let comp = ev
                    .data
                    .get("complexity")
                    .and_then(Value::as_u64)
                    .and_then(|v| u8::try_from(v).ok())
                    .unwrap_or(0);
                let diff = ev
                    .data
                    .get("difficulty")
                    .and_then(Value::as_u64)
                    .and_then(|v| u8::try_from(v).ok())
                    .unwrap_or(0);
                let pop: Vec<Vec<longhorizen_core::ledger::Attempt>> =
                    grouped.into_values().collect();
                let cand_indices: Vec<usize> = pop
                    .iter()
                    .enumerate()
                    .filter_map(|(i, h)| {
                        let f = h.first()?;
                        (f.family == fam && f.complexity == comp && f.difficulty == diff)
                            .then_some(i)
                    })
                    .collect();
                let q = RecommendQuery {
                    operation: ev.data.get("operation").and_then(Value::as_str),
                    role: ev.data.get("role").and_then(Value::as_str),
                    sources: ev.data.get("sources").and_then(Value::as_str),
                    risk: ev.data.get("risk").and_then(Value::as_str),
                    profile: ev.data.get("profile").and_then(Value::as_str),
                    ..Default::default()
                };
                let rec = recommend(&pop, &cand_indices, &q, now_s);
                match (rec.recommendation, att_by_seq.get(&ev.seq.get())) {
                    (None, _) => abstain += 1,
                    (Some(pick), Some(actual)) => {
                        if actual.model != pick.model || actual.effort != pick.effort {
                            different += 1;
                        } else if !actual.verdict.is_some_and(Verdict::is_scored) {
                            pending += 1;
                        } else {
                            let p_thou = laplace_fixed3(pick.passed, pick.starts).thousandths();
                            let y_thou = if longhorizen_core::ledger::accepted(actual) {
                                1_000
                            } else {
                                0
                            };
                            by_family
                                .entry(actual.family.clone())
                                .or_default()
                                .push((p_thou, y_thou));
                        }
                    }
                    _ => {}
                }
            }
        }
        prefix.push(ev.clone());
    }

    let mut fam_out = Map::new();
    for (fam, rows) in by_family {
        let n = u64::try_from(rows.len()).unwrap_or(1);
        let brier_micro: u128 = rows
            .iter()
            .map(|&(p, y)| {
                let d = i128::from(p) - i128::from(y);
                u128::try_from(d * d).unwrap_or(0)
            })
            .sum::<u128>()
            / u128::from(n);
        let passed =
            u64::try_from(rows.iter().filter(|&&(_, y)| y == 1_000).count()).unwrap_or(u64::MAX);
        fam_out.insert(
            fam,
            json!({
                "matched": rows.len(),
                "passed": passed,
                "brier_micro": brier_micro,
            }),
        );
    }

    Ok(json!({
        "starts": starts,
        "abstained": abstain,
        "different_unobserved": different,
        "unscored": pending,
        "by_family": fam_out,
    }))
}

fn pilot_current_conn(conn: &Connection, project: &str) -> Result<Value> {
    ensure_governance_tables(conn)?;
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT seq, body FROM policy_history WHERE project=?1 ORDER BY seq DESC LIMIT 1",
            params![project],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((seq, body)) => {
            let mut val: Value = serde_json::from_str(&body)?;
            if let Some(m) = val.as_object_mut() {
                m.insert("version".to_string(), json!(seq));
            }
            Ok(val)
        }
        None => Ok(json!({ "active": false, "reason": "default routing" })),
    }
}

fn pilot_append_conn(conn: &Connection, project: &str, actor: &str, body: &Value) -> Result<Value> {
    let encoded =
        canonical_py_json(body).map_err(|e| anyhow!("pilot policy JSON encoding failed: {e}"))?;
    let received = now_rfc3339()?;
    conn.execute(
        "INSERT INTO policy_history(project, received, actor, body) VALUES (?1, ?2, ?3, ?4)",
        params![project, received, actor, encoded],
    )?;
    pilot_current_conn(conn, project)
}

fn pilot_stop_conn(
    conn: &Connection,
    project: &str,
    actor: &str,
    policy: &Value,
    reason: &str,
) -> Result<Value> {
    let body = json!({
        "active": false,
        "previous": policy.get("version").cloned().unwrap_or(Value::Null),
        "restored": policy.get("baseline").cloned().unwrap_or(Value::Null),
        "reason": reason,
    });
    pilot_append_conn(conn, project, actor, &body)
}

/// Checks invariants for any active pilot policy using an existing connection and rolls back
/// automatically if any safety condition is violated.
pub(crate) fn pilot_check_conn(conn: &Connection, project: &str, actor: &str) -> Result<Value> {
    let policy = pilot_current_conn(conn, project)?;
    if policy.get("active").and_then(Value::as_bool) != Some(true) {
        return Ok(policy);
    }

    let mut stmt = conn.prepare(
        "SELECT seq, project, task, kind, actor, received, request, payload \
         FROM events WHERE project=?1 ORDER BY seq",
    )?;
    let iter = stmt.query_map(params![project], |r| {
        let seq_raw: i64 = r.get(0)?;
        let payload_str: String = r.get(7)?;
        let seq = longhorizen_core::types::EventSeq::new(seq_raw).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Integer,
                Box::new(e),
            )
        })?;
        let data: Value = serde_json::from_str(&payload_str).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(e))
        })?;
        Ok(EventRecord {
            seq,
            project: r.get(1)?,
            task: r.get(2)?,
            kind: r.get(3)?,
            actor: r.get(4)?,
            received_iso: r.get(5)?,
            request: r.get(6)?,
            data,
        })
    })?;
    let mut events = Vec::new();
    for item in iter {
        events.push(item?);
    }

    let attempts = project_raw_attempts(&events)?;
    let pver = policy.get("version").and_then(Value::as_i64);
    let pilot_tasks: BTreeSet<&str> = attempts
        .iter()
        .filter(|a| a.pilot_version == pver && pver.is_some())
        .map(|a| a.task.as_str())
        .collect();
    let rows: Vec<&RawAttemptMeta> = attempts
        .iter()
        .filter(|a| pilot_tasks.contains(a.task.as_str()))
        .collect();
    let spent: u64 = rows.iter().filter_map(|a| a.tokens).sum();
    let allowance = policy.get("allowance").and_then(Value::as_u64).unwrap_or(0);
    let through = policy.get("through").and_then(Value::as_i64).unwrap_or(0);
    let evidence_tasks: BTreeSet<&str> = policy
        .get("evidence")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let now_s = OffsetDateTime::now_utc().unix_timestamp();
    let expired = policy
        .get("expires")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_epoch_secs)
        .is_none_or(|exp| now_s >= exp);
    let runtime_changed = policy.get("algorithm").and_then(Value::as_str) != Some(POLICY)
        || policy.get("runtime").and_then(Value::as_str) != Some(default_runtime_stamp().as_str());
    let ev_changed = events.iter().any(|e| {
        e.seq.get() > through && evidence_tasks.contains(e.task.as_str()) && e.kind != "note"
    });
    let critical = rows.iter().any(|a| {
        a.critical == Some(true)
            || a.reopened == Some(true)
            || a.defect.as_deref().is_some_and(|d| {
                let prefix = d.split(':').next().unwrap_or("");
                matches!(prefix, "unsafe-sharing" | "duplicate-dispatch")
            })
    });
    let incomplete_tel = rows.iter().any(|a| {
        a.state != AttemptState::Working
            && (a.tokens.is_none() || a.seconds_val.is_none() || a.fresh.is_none())
    });
    let incomplete_rev = rows.iter().any(|a| {
        a.state == AttemptState::Reviewed
            && (a.critical.is_none() || a.review_seconds_val.is_none())
    });

    let reason = if expired {
        Some("expired")
    } else if runtime_changed {
        Some("policy version changed")
    } else if ev_changed {
        Some("supporting evidence changed")
    } else if critical {
        Some("critical outcome")
    } else if incomplete_tel {
        Some("incomplete pilot telemetry")
    } else if incomplete_rev {
        Some("incomplete independent pilot review")
    } else if spent > allowance {
        Some("pilot allowance exceeded")
    } else {
        None
    };

    if let Some(r) = reason {
        pilot_stop_conn(conn, project, actor, &policy, r)
    } else {
        let mut out = policy;
        let outstanding = rows
            .iter()
            .filter(|a| a.state != AttemptState::Reviewed)
            .count();
        if let Some(m) = out.as_object_mut() {
            m.insert("spent".to_string(), json!(spent));
            m.insert(
                "remaining".to_string(),
                json!(allowance.saturating_sub(spent)),
            );
            m.insert("outstanding".to_string(), json!(outstanding));
        }
        Ok(out)
    }
}

/// Checks active pilot invariants and automatically rolls back if violated.
pub fn pilot_check(db: &mut HubDb, project: &str, actor: &str) -> Result<Value> {
    let tx = db.transaction()?;
    let res = pilot_check_conn(tx.conn(), project, actor)?;
    tx.commit()?;
    Ok(res)
}

/// Returns the current pilot status after running invariant checks.
pub fn pilot_status(db: &mut HubDb, project: &str, actor: Option<&str>) -> Result<Value> {
    pilot_check(db, project, actor.unwrap_or("local"))
}

/// Stops an active pilot with an explicit reason.
pub fn pilot_stop(db: &mut HubDb, project: &str, actor: &str, reason: &str) -> Result<Value> {
    if actor.trim().is_empty() {
        bail!("identify the approving session");
    }
    let tx = db.transaction()?;
    let policy = pilot_check_conn(tx.conn(), project, actor)?;
    let out = if policy.get("active").and_then(Value::as_bool) == Some(true) {
        pilot_stop_conn(tx.conn(), project, actor, &policy, reason)?
    } else {
        policy
    };
    tx.commit()?;
    Ok(out)
}

/// Enables a new pilot policy after verifying the promotion gate manifest.
pub fn pilot_enable(db: &mut HubDb, req: &PilotEnableRequest<'_>) -> Result<Value> {
    if req.actor.trim().is_empty() {
        bail!("identify the approving session");
    }
    if !(1..=10).contains(&req.percent) {
        bail!("pilot percent must be within 1..=10");
    }
    let tx = db.transaction()?;
    let policy = pilot_check_conn(tx.conn(), req.project, req.actor)?;
    if policy.get("active").and_then(Value::as_bool) == Some(true) {
        bail!("stop the existing pilot before another activation");
    }
    let events = db.history(req.project, None, None)?;
    let spec = spec_for(&events, req.series, req.path)?;
    let gate = compare_gate_events(&events, &spec)?;
    if gate.get("eligible_for_review").and_then(Value::as_bool) != Some(true)
        || gate.get("manifest").and_then(Value::as_str) != Some(req.manifest)
    {
        bail!("pilot requires a current, eligible comparison manifest");
    }
    let peak = gate.get("peak_tokens").and_then(Value::as_u64).unwrap_or(0);
    if req.allowance < peak {
        bail!("pilot allowance cannot fund one observed peak");
    }
    let now = OffsetDateTime::now_utc();
    let gate_exp = gate
        .get("evidence_expires")
        .and_then(Value::as_str)
        .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
        .ok_or_else(|| anyhow!("missing gate expiration"))?;
    let expires = (now + Duration::days(14)).min(gate_exp);
    if now >= expires {
        bail!("supporting evidence expired before approval");
    }
    let evidence: Vec<String> = spec
        .get("pairs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .flat_map(|p| {
                    ["baseline", "candidate"].into_iter().filter_map(move |s| {
                        p.get(s).and_then(Value::as_str).map(ToString::to_string)
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let body = json!({
        "active": true,
        "algorithm": POLICY,
        "runtime": gate.get("runtime").cloned().unwrap_or(Value::Null),
        "through": gate.get("through").cloned().unwrap_or(Value::Null),
        "expires": expires.format(&Rfc3339)?,
        "allowance": req.allowance,
        "approval": req.approval,
        "manifest": req.manifest,
        "scope": gate.get("scope").cloned().unwrap_or(Value::Null),
        "candidate": gate.get("candidate").cloned().unwrap_or(Value::Null),
        "baseline": gate.get("baseline").cloned().unwrap_or(Value::Null),
        "peak": peak,
        "percent": req.percent,
        "evidence": evidence,
    });
    let out = pilot_append_conn(tx.conn(), req.project, req.actor, &body)?;
    tx.commit()?;
    Ok(out)
}

/// Allocates a new pilot start assignment with deterministic sampling and capacity checks.
pub fn pilot_allocate(db: &mut HubDb, req: &PilotAllocateRequest<'_>) -> Result<Value> {
    let tx = db.transaction()?;
    let original_digest = digest_value(req.data)
        .map_err(|e| anyhow!("digest failed: {e}"))?
        .to_hex();
    let policy = pilot_check_conn(tx.conn(), req.project, req.actor)?;
    if policy.get("active").and_then(Value::as_bool) != Some(true) {
        tx.commit()?;
        return Ok(json!({
            "held": true,
            "active": false,
            "reason": policy.get("reason").cloned().unwrap_or(json!("inactive")),
        }));
    }
    if let Some(prev) = db.find_by_request(req.project, req.key)? {
        if prev.kind == "start"
            && prev.actor == req.actor
            && prev.data.get("pilot_request").and_then(Value::as_str)
                == Some(original_digest.as_str())
        {
            tx.commit()?;
            return Ok(json!({
                "held": true,
                "receipt": prev.seq.get(),
                "replay": true,
                "reason": "already assigned; resume the original task without dispatching again",
            }));
        }
        bail!("request key used for a different assignment");
    }

    let data = req
        .data
        .as_object()
        .ok_or_else(|| anyhow!("pilot task data must be an object"))?;
    let scope = policy
        .get("scope")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("pilot policy missing scope"))?;
    for f in SCOPE_FIELDS
        .iter()
        .chain(CONTEXT_FIELDS.iter())
        .chain(["reuse"].iter())
    {
        if data.get(*f) != scope.get(*f) {
            bail!("task is outside the approved low-risk class");
        }
    }
    if data.get("risk").and_then(Value::as_str) != Some("low") {
        bail!("task is outside the approved low-risk class");
    }
    let has_holdout = data
        .get("tags")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|t| t.as_str() == Some("holdout")));
    let input_dig = data
        .get("input_digest")
        .and_then(Value::as_str)
        .unwrap_or("");
    if has_holdout
        || !is_known_label(data.get("objective"))
        || !is_known_label(data.get("source_group"))
        || !valid_sha256_hex(input_dig)
    {
        bail!(
            "supply a fresh objective, source group and lowercase input SHA-256 outside the evaluation set"
        );
    }

    let existing_events = db.history(req.project, None, None)?;
    let existing = project_raw_attempts(&existing_events)?;
    let obj_str = data.get("objective").and_then(Value::as_str);
    if existing
        .iter()
        .any(|a| a.input_digest.as_deref() == Some(input_dig) || a.objective.as_deref() == obj_str)
    {
        bail!("duplicate pilot input or objective; resume the original task");
    }

    let outstanding = policy
        .get("outstanding")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let remaining = policy.get("remaining").and_then(Value::as_u64).unwrap_or(0);
    let peak = policy.get("peak").and_then(Value::as_u64).unwrap_or(0);
    if outstanding > 0 || remaining < peak {
        bail!("resolve the previous pilot review or revisit the remaining budget");
    }
    let pct = req
        .capacity_percent
        .filter(|c| *c > 5)
        .ok_or_else(|| anyhow!("refresh capacity or wait for more allowance"))?;

    let manifest = policy.get("manifest").and_then(Value::as_str).unwrap_or("");
    let sample_digest = digest_value(&json!([manifest, obj_str]))
        .map_err(|e| anyhow!("sampling digest failed: {e}"))?;
    let sample_byte = u64::from(sample_digest.as_bytes()[31]);
    let target_pct = policy.get("percent").and_then(Value::as_u64).unwrap_or(0);
    let sampled = (sample_byte % 100) < target_pct;
    let pick_key = if sampled { "candidate" } else { "baseline" };
    let pick = policy
        .get(pick_key)
        .and_then(Value::as_array)
        .filter(|arr| arr.len() == 2)
        .ok_or_else(|| anyhow!("pilot policy missing {pick_key} setting"))?;
    let baseline = policy
        .get("baseline")
        .and_then(Value::as_array)
        .filter(|arr| arr.len() == 2)
        .ok_or_else(|| anyhow!("pilot policy missing baseline setting"))?;

    let mut sel = data.clone();
    sel.insert("pilot_request".to_string(), Value::String(original_digest));
    sel.insert(
        "pilot_version".to_string(),
        policy.get("version").cloned().unwrap_or(Value::Null),
    );
    sel.insert("proposed".to_string(), Value::Array(pick.clone()));
    sel.insert("sampled".to_string(), json!(sampled));
    sel.insert("capacity_percent".to_string(), json!(pct));
    sel.insert(
        "policy_manifest".to_string(),
        Value::String(manifest.to_string()),
    );
    sel.insert(
        "through".to_string(),
        policy.get("through").cloned().unwrap_or(Value::Null),
    );

    if !is_known_label(sel.get("override_reason")) {
        let cur_m = sel.get("model").and_then(Value::as_str);
        let cur_e = sel.get("effort").and_then(Value::as_str);
        if cur_m != baseline[0].as_str() || cur_e != baseline[1].as_str() {
            bail!("expected approved baseline or an explicit override reason");
        }
        sel.insert("model".to_string(), pick[0].clone());
        sel.insert("effort".to_string(), pick[1].clone());
    }

    let seq = db.record(
        req.project,
        req.actor,
        req.key,
        "start",
        &Value::Object(sel.clone()),
    )?;
    tx.commit()?;
    Ok(json!({
        "receipt": seq,
        "event": "start",
        "project": req.project,
        "policy": policy.get("version").cloned().unwrap_or(Value::Null),
        "model": sel.get("model").cloned().unwrap_or(Value::Null),
        "effort": sel.get("effort").cloned().unwrap_or(Value::Null),
        "proposed": pick,
        "override": sel.get("override_reason").cloned().unwrap_or(Value::Null),
        "sampled": sampled,
    }))
}

/// Allocates a pilot retry assignment matching `governance.py:pilot_retry`.
pub fn pilot_retry(db: &mut HubDb, req: &PilotRetryRequest<'_>) -> Result<Value> {
    let tx = db.transaction()?;
    let policy = pilot_check_conn(tx.conn(), req.project, req.actor)?;
    let active = policy.get("active").and_then(Value::as_bool) == Some(true);
    let pver = policy.get("version").and_then(Value::as_i64);
    if !active || pver != Some(req.original_pilot_version) {
        tx.commit()?;
        return Ok(json!({
            "held": true,
            "reason": "original pilot expired, stopped or superseded",
        }));
    }
    let req_digest = digest_value(req.data)
        .map_err(|e| anyhow!("digest failed: {e}"))?
        .to_hex();
    if let Some(prev) = db.find_by_request(req.project, req.key)? {
        if prev.kind == "retry"
            && prev.actor == req.actor
            && prev.data.get("pilot_request").and_then(Value::as_str) == Some(req_digest.as_str())
        {
            tx.commit()?;
            return Ok(json!({
                "held": true,
                "receipt": prev.seq.get(),
                "replay": true,
                "reason": "already assigned; resume the original retry",
            }));
        }
        bail!("request key used for a different assignment");
    }

    let outstanding = policy
        .get("outstanding")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let remaining = policy.get("remaining").and_then(Value::as_u64).unwrap_or(0);
    let peak = policy.get("peak").and_then(Value::as_u64).unwrap_or(0);
    if outstanding > 0 || remaining < peak {
        bail!("resolve the previous pilot review or revisit the remaining budget");
    }
    let pct = req
        .capacity_percent
        .filter(|c| *c > 5)
        .ok_or_else(|| anyhow!("refresh capacity or wait for more allowance"))?;

    let mut data = req
        .data
        .as_object()
        .cloned()
        .ok_or_else(|| anyhow!("retry data must be an object"))?;
    let cur_setting = json!([
        data.get("model").cloned().unwrap_or(Value::Null),
        data.get("effort").cloned().unwrap_or(Value::Null),
    ]);
    let matches_approved = policy.get("candidate") == Some(&cur_setting)
        || policy.get("baseline") == Some(&cur_setting);
    if !matches_approved && !is_known_label(data.get("override_reason")) {
        bail!("record an override reason before using an untested repair setting");
    }
    data.insert(
        "pilot_version".to_string(),
        policy.get("version").cloned().unwrap_or(Value::Null),
    );
    data.insert("pilot_request".to_string(), Value::String(req_digest));
    data.insert("capacity_percent".to_string(), json!(pct));
    data.insert(
        "policy_manifest".to_string(),
        policy.get("manifest").cloned().unwrap_or(Value::Null),
    );
    data.insert(
        "through".to_string(),
        policy.get("through").cloned().unwrap_or(Value::Null),
    );

    let seq = db.record(
        req.project,
        req.actor,
        req.key,
        "retry",
        &Value::Object(data.clone()),
    )?;
    tx.commit()?;
    Ok(json!({
        "receipt": seq,
        "event": "retry",
        "project": req.project,
        "policy": policy.get("version").cloned().unwrap_or(Value::Null),
        "model": data.get("model").cloned().unwrap_or(Value::Null),
        "effort": data.get("effort").cloned().unwrap_or(Value::Null),
        "override": data.get("override_reason").cloned().unwrap_or(Value::Null),
    }))
}

/// Lists stored forecasts enriched with matched production outcomes (`analytics.py:forecasts`).
pub fn forecasts_list(db: &HubDb, project: &str) -> Result<Vec<ForecastRow>> {
    if !db.has_table("forecasts")? {
        return Ok(Vec::new());
    }
    let events = db.history(project, None, None)?;
    let raw = project_raw_attempts(&events)?;
    let mut linked: BTreeMap<(String, Option<i64>), &RawAttemptMeta> = BTreeMap::new();
    for a in &raw {
        if a.cohort == Cohort::Production {
            let assigned = a.extra.get("assigned_at").and_then(Value::as_i64);
            linked.insert((a.task.clone(), assigned), a);
        }
    }

    let mut stmt = db
        .conn()
        .prepare("SELECT seq, task, payload FROM forecasts WHERE project=?1 ORDER BY seq")?;
    let iter = stmt.query_map(params![project], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for item in iter {
        let (seq, task, payload) = item?;
        let mut body: Value = serde_json::from_str(&payload)?;
        let assigned = body.get("assigned_at").and_then(Value::as_i64);
        let key = (format!("legacy/production/{task}"), assigned);
        let ans = linked.get(&key).copied().filter(|a| {
            let Some(scope) = body.get("scope").and_then(Value::as_object) else {
                return false;
            };
            scope.get("family").and_then(Value::as_str) == Some(a.family.as_str())
                && scope.get("complexity").and_then(Value::as_u64) == Some(u64::from(a.complexity))
                && scope.get("difficulty").and_then(Value::as_u64) == Some(u64::from(a.difficulty))
        });
        let pick = body.get("recommendation").and_then(Value::as_object);
        let matched = match (pick, ans) {
            (Some(p), Some(a)) => Some(
                p.get("model").and_then(Value::as_str) == Some(a.model.as_str())
                    && p.get("effort").and_then(Value::as_str) == Some(a.effort.as_str()),
            ),
            _ => None,
        };
        if let Some(m) = body.as_object_mut() {
            m.insert("forecast".to_string(), json!(seq));
            m.insert("task".to_string(), Value::String(task.clone()));
            m.insert(
                "actual".to_string(),
                ans.map_or(Value::Null, |a| json!([a.model, a.effort])),
            );
            m.insert(
                "outcome".to_string(),
                ans.and_then(|a| a.verdict)
                    .map_or(Value::Null, |v| json!(v.as_str())),
            );
            m.insert("matched".to_string(), json!(matched));
        }
        out.push(ForecastRow {
            forecast: seq,
            task,
            body,
        });
    }
    Ok(out)
}

/// Computes the DB-backed outcomes summary matching `analytics.py:outcomes_report`.
pub fn outcomes_report_db(db: &HubDb, project: &str) -> Result<Value> {
    let events = db.history(project, None, None)?;
    let attempts = project_raw_attempts(&events)?;
    let fc = forecasts_list(db, project)?;
    let mut queue_runs = 0usize;
    let mut queue_calls = 0usize;
    let mut queue_stopped = 0usize;
    let mut through_run: Option<i64> = None;

    if db.has_table("queue_runs")? {
        let mut stmt = db
            .conn()
            .prepare("SELECT seq, body FROM queue_runs WHERE project=?1 ORDER BY seq")?;
        let iter = stmt.query_map(params![project], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        for item in iter {
            let (seq, body_str) = item?;
            queue_runs += 1;
            through_run = Some(seq);
            if let Ok(v) = serde_json::from_str::<Value>(&body_str) {
                queue_calls = queue_calls.saturating_add(
                    usize::try_from(v.get("calls").and_then(Value::as_u64).unwrap_or(0))
                        .unwrap_or(0),
                );
                if v.get("stopped").and_then(Value::as_bool) == Some(true) {
                    queue_stopped += 1;
                }
            }
        }
    }

    let live_starts: Vec<&RawAttemptMeta> = attempts
        .iter()
        .filter(|a| a.cohort == Cohort::Live && a.extra.get("ref").is_none() && a.factor.is_none())
        .collect();
    let overrides = live_starts
        .iter()
        .filter(|a| is_known_label(a.extra.get("override_reason")))
        .count();
    let known_source_counts = live_starts
        .iter()
        .filter(|a| a.extra.get("source_count").is_some_and(|v| !v.is_null()))
        .count();
    let research_calls: BTreeSet<&str> =
        attempts.iter().filter_map(|a| a.call.as_deref()).collect();
    let research_answers = attempts.iter().filter(|a| a.call.is_some()).count();
    let corrections = events.iter().filter(|e| e.kind == "correct").count();
    let abstained = fc
        .iter()
        .filter(|f| f.body.get("recommendation").is_none_or(Value::is_null))
        .count();
    let linked = fc
        .iter()
        .filter(|f| f.body.get("actual").is_some_and(|v| !v.is_null()))
        .count();

    Ok(json!({
        "through": events.last().map_or(0, |e| e.seq.get()),
        "classification": {
            "overrides": overrides,
            "known_source_counts": known_source_counts,
        },
        "research": {
            "calls": research_calls.len(),
            "answers": research_answers,
        },
        "forecasts": {
            "recorded": fc.len(),
            "abstained": abstained,
            "linked": linked,
        },
        "queue": {
            "runs": queue_runs,
            "calls": queue_calls,
            "stopped": queue_stopped,
            "through_run": through_run,
            "coverage": if queue_runs > 0 {
                "explicit runs since instrumentation"
            } else {
                "no recorded runs"
            },
        },
        "corrections": corrections,
    }))
}
