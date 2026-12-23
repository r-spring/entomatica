//! Atomic filesystem helpers and `outcomes/*.json` ingestion matching `hub_io.py`.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use longhorizen_core::canonical_json::digest_value;
use longhorizen_core::normalize::{normalize_model, normalize_setting};
use longhorizen_core::outcome::{
    OutcomeDisposition, PreparedOutcome, RawAdvisory, RawHumanReview, RawLabels, RawOutcomeReceipt,
    prepare_card_outcome,
};
use longhorizen_core::types::{
    Family, MilliSeconds, Operation, OutcomeSource, Resolution, Role, Sources,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::db::{HubDb, project_raw_attempts};

/// Hold reasons preserved from card advisory snapshots, matching `hub_io.py:CARD_HOLDS`.
const CARD_HOLDS: &[&str] = &[
    "incomplete cost or review",
    "below quality floor",
    "sparse evidence",
    "unknown setting",
    "incomplete linked work",
    "partial objective",
    "critical error requires review",
    "reopened task requires review",
    "mixed profiles",
    "unsupported setting",
    "incomplete class labels",
    "manual decision",
    "no matching scope",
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

/// Generates a random 16-byte lowercase hex suffix without external RNG deps beyond `getrandom`.
fn random_hex_suffix() -> Result<String> {
    let mut buf = [0u8; 16];
    getrandom::fill(&mut buf).map_err(|e| anyhow!("getrandom failed: {e}"))?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for b in buf {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    Ok(out)
}

fn temp_path_for(target: &Path) -> Result<PathBuf> {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let suffix = random_hex_suffix()?;
    let tmp_name = format!(".{name}.{suffix}.tmp");
    match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Ok(parent.join(tmp_name)),
        _ => Ok(PathBuf::from(tmp_name)),
    }
}

/// Atomically writes `bytes` to `path` via a unique temp file and rename with Windows retry loop.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    let tmp = temp_path_for(path)?;
    let write_res = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .with_context(|| format!("failed to create temp file {}", tmp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("failed to write temp file {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync temp file {}", tmp.display()))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    let mut last_err = None;
    for attempt in 0..8u64 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let retryable = err.kind() == std::io::ErrorKind::PermissionDenied
                    || err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::AlreadyExists;
                last_err = Some(err);
                if !retryable || attempt == 7 {
                    break;
                }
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

/// Writes `bytes` to `path` only if `path` does not already exist (no-clobber via hard link).
///
/// Returns `Ok(true)` if newly created, `Ok(false)` if `path` already existed.
pub fn write_once(path: &Path, bytes: &[u8]) -> Result<bool> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    if path.exists() {
        return Ok(false);
    }
    let tmp = temp_path_for(path)?;
    let write_res = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .with_context(|| format!("failed to create temp file {}", tmp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("failed to write temp file {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync temp file {}", tmp.display()))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }

    let link_res = fs::hard_link(&tmp, path);
    let _ = fs::remove_file(&tmp);
    match link_res {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err).with_context(|| format!("failed to hard-link {}", path.display())),
    }
}

/// Parses a signed decimal percentage token (e.g. `-1.25`, `"0.4"`, `2`) into integer basis points
/// (`pct * 100`) without any floating-point arithmetic.
fn parse_pct_to_bps(val: &Value) -> Result<i32> {
    let raw = match val {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => bail!("quota_delta_pct must be a number or decimal string"),
    };
    if raw.is_empty() {
        bail!("empty quota_delta_pct");
    }
    let (neg, rest) = if let Some(r) = raw.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = raw.strip_prefix('+') {
        (false, r)
    } else {
        (false, raw.as_str())
    };
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((a, b)) => (a, b),
        None => (rest, ""),
    };
    if (int_part.is_empty() && frac_part.is_empty())
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        bail!("invalid quota_delta_pct '{raw}'");
    }
    let whole: i64 = if int_part.is_empty() {
        0
    } else {
        int_part
            .parse()
            .context("quota_delta_pct integer overflow")?
    };
    let mut frac_bps: i64 = 0;
    let mut scale: i64 = 10;
    for b in frac_part.bytes().take(2) {
        frac_bps = frac_bps.saturating_add(i64::from(b - b'0') * scale);
        scale /= 10;
    }
    if let Some(&third) = frac_part.as_bytes().get(2)
        && third >= b'5'
    {
        frac_bps = frac_bps.saturating_add(1);
    }
    let mag = whole
        .checked_mul(100)
        .and_then(|v| v.checked_add(frac_bps))
        .ok_or_else(|| anyhow!("quota_delta_pct overflow"))?;
    let signed = if neg {
        mag.checked_neg()
            .ok_or_else(|| anyhow!("quota_delta_pct overflow"))?
    } else {
        mag
    };
    i32::try_from(signed).map_err(|_| anyhow!("quota_delta_bps exceeds i32 range"))
}

/// Parses a non-negative seconds JSON value (number or string) into integer milliseconds using
/// zero floating-point arithmetic.
fn parse_seconds_to_ms(val: &Value, field: &str) -> Result<u64> {
    let raw = match val {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.trim().to_string(),
        _ => bail!("{field} must be a non-negative number"),
    };
    MilliSeconds::from_seconds_str(&raw)
        .map(MilliSeconds::get)
        .map_err(|e| anyhow!("invalid {field}: {e}"))
}

fn parse_labels(val: &Value, field: &str) -> Result<RawLabels> {
    let obj = val
        .as_object()
        .ok_or_else(|| anyhow!("missing '{field}' object"))?;
    let fam = obj
        .get("family")
        .and_then(Value::as_str)
        .and_then(Family::parse_str)
        .ok_or_else(|| anyhow!("{field}.family invalid"))?;
    let op = obj
        .get("operation")
        .and_then(Value::as_str)
        .and_then(Operation::parse_str)
        .ok_or_else(|| anyhow!("{field}.operation invalid"))?;
    let complexity = obj
        .get("complexity")
        .and_then(Value::as_u64)
        .and_then(|v| u8::try_from(v).ok())
        .ok_or_else(|| anyhow!("{field}.complexity invalid"))?;
    let difficulty = obj
        .get("difficulty")
        .and_then(Value::as_u64)
        .and_then(|v| u8::try_from(v).ok())
        .ok_or_else(|| anyhow!("{field}.difficulty invalid"))?;
    let role = obj
        .get("role")
        .and_then(Value::as_str)
        .and_then(Role::parse_str)
        .ok_or_else(|| anyhow!("{field}.role invalid"))?;
    let sources = obj
        .get("sources")
        .and_then(Value::as_str)
        .and_then(Sources::parse_str)
        .ok_or_else(|| anyhow!("{field}.sources invalid"))?;
    Ok(RawLabels {
        family: fam,
        operation: op,
        complexity,
        difficulty,
        role,
        sources,
    })
}

fn parse_source(s: &str) -> Result<OutcomeSource> {
    match s {
        "entomatical" => Ok(OutcomeSource::Entomatical),
        "entomatica" => Ok(OutcomeSource::Entomatica),
        other => bail!("unsupported outcome source '{other}'"),
    }
}

fn parse_resolution(s: &str) -> Result<Resolution> {
    match s {
        "finished" => Ok(Resolution::Finished),
        "merged" => Ok(Resolution::Merged),
        "done" => Ok(Resolution::Done),
        "cancelled" => Ok(Resolution::Cancelled),
        "discarded" => Ok(Resolution::Discarded),
        other => bail!("unsupported resolution '{other}'"),
    }
}

fn req_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("missing string field '{key}'"))
}

fn opt_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

/// Parses an `outcomes/*.json` [`Value`] matching Python `hub_io.py` wire fields
/// (`active_seconds`, `elapsed_seconds`, `quota_delta_pct`, `tokens_measured`,
/// `fresh_tokens_measured`) into a [`RawOutcomeReceipt`] using exact zero-float math.
pub fn parse_outcome_json_value(value: &Value) -> Result<RawOutcomeReceipt> {
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("outcome receipt must be a JSON object"))?;
    let version = obj
        .get("version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| anyhow!("missing or invalid integer 'version'"))?;
    let source = parse_source(req_str(obj, "source")?)?;
    let card_id = req_str(obj, "card_id")?.to_string();
    let objective = req_str(obj, "objective")?.to_string();
    let input_digest = req_str(obj, "input_digest")?.to_string();
    let project_hash = req_str(obj, "project_hash")?.to_string();
    let inferred = parse_labels(
        obj.get("inferred")
            .ok_or_else(|| anyhow!("missing 'inferred'"))?,
        "inferred",
    )?;
    let selected = parse_labels(
        obj.get("selected")
            .ok_or_else(|| anyhow!("missing 'selected'"))?,
        "selected",
    )?;
    let advisory = match obj.get("advisory") {
        None | Some(Value::Null) => None,
        Some(Value::Object(a)) => Some(RawAdvisory {
            model: opt_str(a, "model"),
            effort: opt_str(a, "effort"),
            hold_reason: opt_str(a, "hold_reason"),
        }),
        Some(_) => bail!("invalid 'advisory' object"),
    };
    let human_review = match obj.get("human_review") {
        None | Some(Value::Null) => None,
        Some(Value::Object(hr)) => Some(RawHumanReview {
            verdict: req_str(hr, "verdict")?.to_string(),
            reviewer: opt_str(hr, "reviewer"),
            evidence: req_str(hr, "evidence")?.to_string(),
        }),
        Some(_) => bail!("invalid 'human_review' object"),
    };
    let independent_review_required = obj
        .get("independent_review_required")
        .and_then(Value::as_bool)
        .ok_or_else(|| anyhow!("missing boolean 'independent_review_required'"))?;
    let interrupted = obj
        .get("interrupted")
        .and_then(Value::as_bool)
        .ok_or_else(|| anyhow!("missing boolean 'interrupted'"))?;
    let profile = req_str(obj, "profile")?.to_string();
    let resolution = parse_resolution(req_str(obj, "resolution")?)?;
    let resolved_at = req_str(obj, "resolved_at")?.to_string();

    let tokens_measured = match obj.get("tokens_measured") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| anyhow!("tokens_measured must be a non-negative integer"))?,
        ),
    };
    let fresh_tokens_measured = match obj.get("fresh_tokens_measured") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| anyhow!("fresh_tokens_measured must be a non-negative integer"))?,
        ),
    };

    let active_ms = match obj.get("active_seconds") {
        Some(v) if !v.is_null() => Some(parse_seconds_to_ms(v, "active_seconds")?),
        _ => obj.get("active_ms").and_then(Value::as_u64),
    };
    let elapsed_ms = match obj.get("elapsed_seconds") {
        Some(v) if !v.is_null() => Some(parse_seconds_to_ms(v, "elapsed_seconds")?),
        _ => obj.get("elapsed_ms").and_then(Value::as_u64),
    };
    let quota_delta_bps = match obj.get("quota_delta_pct") {
        Some(v) if !v.is_null() => Some(parse_pct_to_bps(v)?),
        _ => obj
            .get("quota_delta_bps")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok()),
    };

    Ok(RawOutcomeReceipt {
        version,
        source,
        card_id,
        objective,
        input_digest,
        project_hash,
        inferred,
        selected,
        advisory,
        provider: opt_str(obj, "provider"),
        requested_model: opt_str(obj, "requested_model"),
        served_model: opt_str(obj, "served_model"),
        requested_effort: opt_str(obj, "requested_effort"),
        profile,
        resolution,
        independent_review_required,
        human_review,
        interrupted,
        tokens_measured,
        fresh_tokens_measured,
        quota_delta_bps,
        resolved_at,
        active_ms,
        elapsed_ms,
    })
}

fn bps_to_json_pct(bps: i32) -> Value {
    let neg = bps < 0;
    let abs = i64::from(bps).unsigned_abs();
    let whole = abs / 100;
    let frac = abs % 100;
    let formatted = if frac == 0 {
        if neg {
            format!("-{whole}")
        } else {
            whole.to_string()
        }
    } else {
        let mut f = format!("{frac:02}");
        while f.ends_with('0') {
            f.pop();
        }
        if neg {
            format!("-{whole}.{f}")
        } else {
            format!("{whole}.{f}")
        }
    };
    serde_json::from_str::<Value>(&formatted).unwrap_or(Value::String(formatted))
}

fn build_start_payload(raw: &RawOutcomeReceipt, prep: &PreparedOutcome) -> Value {
    let src = prep.source.as_str();
    let adv = raw.advisory.as_ref();
    let hold_reason = adv.and_then(|a| a.hold_reason.as_deref());
    let advisory_hold: Option<&str> = match hold_reason {
        Some(r) if CARD_HOLDS.contains(&r) => Some(r),
        Some(_) => Some("unknown"),
        None => None,
    };
    let (sug_model, sug_effort) = normalize_setting(
        adv.and_then(|a| a.model.as_deref()).unwrap_or("unknown"),
        adv.and_then(|a| a.effort.as_deref()).unwrap_or("unknown"),
    );
    let req_model_raw = raw.requested_model.as_deref().unwrap_or("unknown");
    let req_model = normalize_model(req_model_raw);
    let class_overridden = raw.selected != raw.inferred;

    json!({
        "family": prep.family.as_str(),
        "operation": prep.operation.as_str(),
        "complexity": prep.complexity.get(),
        "difficulty": prep.difficulty.get(),
        "role": prep.role.as_str(),
        "sources": prep.sources.as_str(),
        "task": prep.task_key,
        "tags": [src],
        "profile": prep.profile,
        "risk": "unknown",
        "objective": prep.objective_key,
        "input_digest": prep.input_digest.to_hex(),
        "method": format!("Opt-in {} card", prep.source.display_name()),
        "model": prep.model,
        "effort": prep.effort,
        "acceptance": "Verify the task result and selected class against the original card.",
        "inferred_family": raw.inferred.family.as_str(),
        "inferred_operation": raw.inferred.operation.as_str(),
        "inferred_complexity": raw.inferred.complexity,
        "inferred_difficulty": raw.inferred.difficulty,
        "inferred_role": raw.inferred.role.as_str(),
        "inferred_sources": raw.inferred.sources.as_str(),
        "class_overridden": class_overridden,
        "effort_source": "requested",
        "provider": prep.provider.as_str(),
        "requested_model": req_model,
        "suggested_model": sug_model,
        "suggested_effort": sug_effort,
        "advisory_hold": advisory_hold,
        "resolved_at": prep.resolved_at,
    })
}

fn build_submit_payload(prep: &PreparedOutcome, raw_value: &Value) -> Value {
    let mut map = Map::new();
    map.insert(
        "result".to_string(),
        Value::String(format!(
            "Review the original card and its checks. Resolution {}",
            prep.resolution.as_str()
        )),
    );
    let seconds_val = raw_value
        .get("active_seconds")
        .filter(|v| !v.is_null())
        .or_else(|| raw_value.get("elapsed_seconds").filter(|v| !v.is_null()))
        .cloned()
        .or_else(|| prep.duration.map(crate::db::ms_to_json_seconds))
        .unwrap_or(Value::Null);
    map.insert("seconds".to_string(), seconds_val);
    map.insert(
        "tokens".to_string(),
        prep.usage.map_or(Value::Null, |u| json!(u.total.get())),
    );
    if let Some(u) = prep.usage
        && let Some(f) = u.fresh
    {
        map.insert("fresh".to_string(), json!(f.get()));
    }
    if let Some(q_val) = raw_value.get("quota_delta_pct").filter(|v| !v.is_null()) {
        map.insert("quota_delta_pct".to_string(), q_val.clone());
    } else if let Some(bps) = prep.quota_delta_bps {
        map.insert("quota_delta_pct".to_string(), bps_to_json_pct(bps));
    }
    Value::Object(map)
}

/// Scans `outcomes_dir` for `*.json` receipts and ingests them into `db` under project
/// `"longhorizen"`, supporting `Discard · Miss`, `unknown` normalization, and late
/// `measurement`/`review` patching.
pub fn collect_card_outcomes(db: &mut HubDb, outcomes_dir: &Path) -> Result<CollectSummary> {
    if !outcomes_dir.is_dir() {
        return Ok(CollectSummary {
            status: Some("No local Entomatical outcome directory".to_string()),
            ..CollectSummary::default()
        });
    }

    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(outcomes_dir)
        .with_context(|| format!("failed to read {}", outcomes_dir.display()))?
    {
        let entry = entry?;
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("json") {
            paths.push(p);
        }
    }
    paths.sort();

    let mut totals = CollectSummary::default();

    for path in paths {
        totals.files = totals.files.saturating_add(1);
        let parsed = (|| -> Result<(OutcomeDisposition, RawOutcomeReceipt, Value)> {
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                bail!("expected a local regular file");
            }
            let text = fs::read_to_string(&path)?;
            let stripped = text.strip_prefix('\u{feff}').unwrap_or(&text);
            let value: Value = serde_json::from_str(stripped)?;
            let raw = parse_outcome_json_value(&value)?;
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| anyhow!("invalid filename stem"))?;
            let disp = prepare_card_outcome(&raw, stem).map_err(|e| anyhow!("{e}"))?;
            Ok((disp, raw, value))
        })();

        let (disp, raw, raw_value) = match parsed {
            Ok(v) => v,
            Err(_) => {
                totals.invalid = totals.invalid.saturating_add(1);
                continue;
            }
        };

        let prep = match disp {
            OutcomeDisposition::Unfinished => {
                totals.unfinished = totals.unfinished.saturating_add(1);
                continue;
            }
            OutcomeDisposition::Ingest(p) => p,
        };

        let start = build_start_payload(&raw, &prep);
        let mut submit_no_ref = build_submit_payload(&prep, &raw_value);
        let task = prep.task_key.clone();
        let actor = format!("card/{}", prep.card_id);

        let tx = db.transaction()?;
        let prior = db.history("longhorizen", Some(&task), None)?;

        if !prior.is_empty() {
            let mut submit_with_ref = submit_no_ref.clone();
            if let Some(m) = submit_with_ref.as_object_mut() {
                m.insert("ref".to_string(), json!(prior[0].seq.get()));
            }
            let same = prior.len() >= 2
                && prior[0].data == start
                && prior[1].kind == "submit"
                && prior[1].data == submit_with_ref;
            let same_card = prior.len() >= 2
                && prior[0].kind == "start"
                && prior[1].kind == "submit"
                && prior[0].data.get("input_digest").and_then(Value::as_str)
                    == start.get("input_digest").and_then(Value::as_str);
            if !same && !same_card {
                tx.commit()?;
                totals.conflict = totals.conflict.saturating_add(1);
                continue;
            }

            let mut measured = false;
            if !same {
                let raw_atts = project_raw_attempts(&prior)?;
                if let Some(cur) = raw_atts.last() {
                    let mut patch = Map::new();
                    if cur.tokens.is_none()
                        && let Some(t) = submit_no_ref.get("tokens").filter(|v| !v.is_null())
                    {
                        patch.insert("tokens".to_string(), t.clone());
                    }
                    if cur.fresh.is_none()
                        && let Some(f) = submit_no_ref.get("fresh").filter(|v| !v.is_null())
                    {
                        patch.insert("fresh".to_string(), f.clone());
                    }
                    if cur.seconds_val.is_none()
                        && let Some(s) = submit_no_ref.get("seconds").filter(|v| !v.is_null())
                    {
                        patch.insert("seconds".to_string(), s.clone());
                    }
                    if cur.quota_delta_pct_val.is_none()
                        && let Some(q) = submit_no_ref
                            .get("quota_delta_pct")
                            .filter(|v| !v.is_null())
                    {
                        patch.insert("quota_delta_pct".to_string(), q.clone());
                    }
                    if (cur.model.is_empty() || cur.model == "unknown") && prep.model != "unknown" {
                        patch.insert("model".to_string(), Value::String(prep.model.clone()));
                    }
                    if (cur.effort.is_empty() || cur.effort == "unknown")
                        && prep.effort != "unknown"
                    {
                        patch.insert("effort".to_string(), Value::String(prep.effort.clone()));
                    }
                    if !patch.is_empty() {
                        let patch_val = Value::Object(patch.clone());
                        let patch_digest = digest_value(&patch_val)
                            .map_err(|e| anyhow!("patch digest failed: {e}"))?
                            .to_hex();
                        let mkey = format!("{task}/measure/{patch_digest}");
                        if !prior.iter().any(|e| e.request == mkey) {
                            patch.insert("ref".to_string(), json!(prior[0].seq.get()));
                            patch.insert("original".to_string(), json!(prior[0].seq.get()));
                            db.append(
                                "longhorizen",
                                &task,
                                &actor,
                                &mkey,
                                "measurement",
                                &Value::Object(patch),
                            )?;
                            measured = true;
                        }
                    }
                }
            }

            if let Some(ref hr) = prep.human_review
                && !prior.iter().any(|e| e.kind == "review")
            {
                let rev_payload = json!({
                    "ref": prior[1].seq.get(),
                    "verdict": hr.verdict,
                    "evidence": hr.evidence,
                });
                db.record(
                    "longhorizen",
                    &hr.reviewer,
                    &format!("{task}/review"),
                    "review",
                    &rev_payload,
                )?;
                totals.reviewed = totals.reviewed.saturating_add(1);
            } else if measured {
                totals.measured = totals.measured.saturating_add(1);
            } else {
                totals.unchanged = totals.unchanged.saturating_add(1);
            }
            tx.commit()?;
            continue;
        }

        let start_seq = db.record(
            "longhorizen",
            &actor,
            &format!("{task}/start"),
            "start",
            &start,
        )?;
        if let Some(m) = submit_no_ref.as_object_mut() {
            m.insert("ref".to_string(), json!(start_seq));
        }
        let sub_seq = db.record(
            "longhorizen",
            &actor,
            &format!("{task}/submit"),
            "submit",
            &submit_no_ref,
        )?;
        if let Some(ref hr) = prep.human_review {
            let rev_payload = json!({
                "ref": sub_seq,
                "verdict": hr.verdict,
                "evidence": hr.evidence,
            });
            db.record(
                "longhorizen",
                &hr.reviewer,
                &format!("{task}/review"),
                "review",
                &rev_payload,
            )?;
            totals.reviewed = totals.reviewed.saturating_add(1);
        } else {
            totals.pending = totals.pending.saturating_add(1);
        }
        tx.commit()?;
    }

    Ok(totals)
}
