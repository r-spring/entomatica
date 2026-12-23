//! Legacy ledger sync, archive reconciliation/snapshots, and Codex session JSONL metering
//! matching `hub_io.py`.
//!
//! All numeric parsing and aggregation uses checked integer arithmetic (zero floats).
//! Line-level Codex metering in [`read_codex_session_file`] can delegate directly to
//! `longhorizen_core::session_meter::parse_codex_session_lines` once merged.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use longhorizen_core::canonical_json::digest_value;
use longhorizen_core::ledger::{EventRecord, parse_rfc3339_epoch_secs};
use longhorizen_core::types::{Cohort, Verdict};
use serde_json::{Map, Value, json};

use crate::db::{HubDb, project_raw_attempts};

const REVIEW_LABELS: &[&str] = &["operation", "role", "sources", "risk"];

/// Validation split hash prefixes matching `hub_io.py:VALIDATION_SPLIT`.
const VALIDATION_SPLIT_SINGLE: &[&str] = &[
    "a26cc025e7770fe2f138",
    "deff88eedef59add5008",
    "7062fa113f3da657248e",
    "b1917354888a42059dfd",
    "09b8b2612e44a8f9393e",
    "2904535d171f4cc906c8",
];

const VALIDATION_SPLIT_JOIN: &[&str] = &[
    "7185088f7134244f2dd6",
    "4641db939c4735d38df6",
    "cec7a7236dd495d157c7",
    "30f375904dfd8d976e95",
    "4dd441ac081046d84809",
];

fn read_json_file(path: &Path) -> Result<Value> {
    let text =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(&text);
    serde_json::from_str(stripped).with_context(|| format!("invalid JSON in {}", path.display()))
}

fn read_jsonl_file(path: &Path) -> Result<Vec<Value>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    let mut rows = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        rows.push(
            serde_json::from_str::<Value>(line)
                .with_context(|| format!("invalid JSONL line in {}", path.display()))?,
        );
    }
    Ok(rows)
}

fn imported_rows(root: &Path) -> Result<Vec<(String, String, Value)>> {
    let reviews_path = root.join("reviews.jsonl");
    let rows = read_jsonl_file(&reviews_path)?;
    let mut task_seq: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = Vec::new();

    for (i, r) in rows.iter().enumerate() {
        let obj = r
            .as_object()
            .ok_or_else(|| anyhow!("reviews.jsonl row {i} must be an object"))?;
        let task_name = obj
            .get("task")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("reviews.jsonl row {i} missing task"))?;
        let count = task_seq.entry(task_name.to_string()).or_insert(0);
        *count = count.saturating_add(1);
        let worker_file = root.join(format!("{task_name}-{count}.json"));
        let worker_val = if worker_file.is_file() {
            Some(read_json_file(&worker_file)?)
        } else {
            None
        };

        let mut data = Map::new();
        for k in [
            "family",
            "complexity",
            "difficulty",
            "model",
            "effort",
            "tokens",
            "evidence",
            "reviewed",
            "estimated_pass",
            "assigned_at",
            "reason",
        ] {
            data.insert(k.to_string(), obj.get(k).cloned().unwrap_or(Value::Null));
        }
        for k in REVIEW_LABELS {
            if let Some(v) = obj.get(*k) {
                if let Some(w) = worker_val.as_ref().and_then(Value::as_object)
                    && w.get(*k) != Some(v)
                {
                    bail!(
                        "{} disagrees on classification field '{k}'",
                        worker_file.display()
                    );
                }
                data.insert((*k).to_string(), v.clone());
            }
        }
        let sec_val = worker_val
            .as_ref()
            .and_then(|w| w.get("seconds"))
            .cloned()
            .unwrap_or(Value::Null);
        let prof_val = worker_val
            .as_ref()
            .and_then(|w| w.get("profile"))
            .cloned()
            .unwrap_or(Value::Null);
        let row_digest = digest_value(r)
            .map_err(|e| anyhow!("failed to digest review row {i}: {e}"))?
            .to_hex();
        data.insert("cohort".to_string(), json!("production"));
        data.insert("state".to_string(), json!("reviewed"));
        data.insert(
            "verdict".to_string(),
            obj.get("outcome").cloned().unwrap_or(Value::Null),
        );
        data.insert("seconds".to_string(), sec_val);
        data.insert("profile".to_string(), prof_val);
        data.insert("digest".to_string(), Value::String(row_digest));
        if let Some(recheck) = obj.get("environment_recheck").and_then(Value::as_str) {
            data.insert(
                "recheck".to_string(),
                json!(format!("production/{recheck}")),
            );
        }
        out.push((
            format!("production/{i}"),
            format!("legacy/production/{task_name}"),
            Value::Object(data),
        ));
    }

    Ok(out)
}

/// Synchronizes legacy `reviews.jsonl` rows into project `"longhorizen"` inside a single
/// `BEGIN IMMEDIATE` transaction.
pub fn sync_legacy(db: &mut HubDb, root: &Path) -> Result<Value> {
    let rows = imported_rows(root)?;
    if rows.is_empty() {
        bail!("empty trial snapshot");
    }
    let tx = db.transaction()?;
    let existing_events = db.history("longhorizen", None, None)?;
    let mut existing: BTreeMap<String, EventRecord> = BTreeMap::new();
    for ev in existing_events {
        if ev.kind == "import" {
            existing.insert(ev.request.clone(), ev);
        }
    }
    let source_keys: BTreeSet<&str> = rows.iter().map(|(k, _, _)| k.as_str()).collect();
    if existing.keys().any(|k| !source_keys.contains(k.as_str())) {
        bail!("source is missing previous trials; sync from the main folder");
    }

    let mut added = 0usize;
    let mut by_cohort: BTreeMap<String, usize> = BTreeMap::new();
    for (key, task, data) in &rows {
        let cohort = data
            .get("cohort")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        *by_cohort.entry(cohort).or_insert(0) += 1;
        if let Some(prev) = existing.get(key) {
            if prev.task != *task || prev.data != *data {
                bail!("historical source changed at {key}; import rolled back");
            }
            continue;
        }
        db.append("longhorizen", task, "ledger", key, "import", data)?;
        added += 1;
    }
    tx.commit()?;

    Ok(json!({
        "added": added,
        "unchanged": rows.len().saturating_sub(added),
        "reviewed": by_cohort,
    }))
}

fn measured_usage_turns(turns: &[Value]) -> Result<Option<(u64, u64, u64, bool)>> {
    if turns.is_empty() {
        return Ok(None);
    }
    let mut inp = 0u64;
    let mut cached = 0u64;
    let mut out = 0u64;
    let mut all_have_cache = true;
    for t in turns {
        let Some(obj) = t.as_object() else {
            return Ok(None);
        };
        let ti = obj
            .get("input_tokens")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("missing input_tokens"))?;
        let to = obj
            .get("output_tokens")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("missing output_tokens"))?;
        let tc = match obj.get("cached_input_tokens") {
            Some(v) => v
                .as_u64()
                .ok_or_else(|| anyhow!("invalid cached_input_tokens"))?,
            None => {
                all_have_cache = false;
                0
            }
        };
        if tc > ti {
            bail!("cached_input_tokens exceeds input_tokens");
        }
        inp = inp
            .checked_add(ti)
            .ok_or_else(|| anyhow!("token overflow"))?;
        cached = cached
            .checked_add(tc)
            .ok_or_else(|| anyhow!("token overflow"))?;
        out = out
            .checked_add(to)
            .ok_or_else(|| anyhow!("token overflow"))?;
    }
    Ok(Some((inp, cached, out, all_have_cache)))
}

/// Previews or applies legacy archive reconciliation for `project` (`"longhorizen"`).
pub fn reconcile_legacy(
    db: &mut HubDb,
    project: &str,
    source: Option<&Path>,
    pin: Option<&str>,
    apply: bool,
) -> Result<Value> {
    if project != "longhorizen" {
        bail!("the original trial archive belongs to longhorizen");
    }
    let root = match source {
        Some(p) => fs::canonicalize(p)
            .with_context(|| format!("failed to resolve source {}", p.display()))?,
        None => std::env::current_dir().context("failed to determine working directory")?,
    };
    let events = db.history(project, None, None)?;
    let src_rows = imported_rows(&root)?;
    let mut originals: BTreeMap<String, &EventRecord> = BTreeMap::new();
    for ev in &events {
        if ev.kind == "import" {
            originals.insert(ev.request.clone(), ev);
        }
    }
    let src_keys: BTreeSet<&str> = src_rows.iter().map(|(k, _, _)| k.as_str()).collect();
    if src_rows.is_empty()
        || originals.len() != src_keys.len()
        || originals.keys().any(|k| !src_keys.contains(k.as_str()))
    {
        bail!("source differs from synced scope; use the matching main folder and sync first");
    }

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut missing: BTreeMap<String, usize> = BTreeMap::new();
    let mut meters: BTreeMap<String, (String, Value)> = BTreeMap::new();

    for (key, task, data) in &src_rows {
        let orig = originals
            .get(key)
            .ok_or_else(|| anyhow!("missing original import {key}"))?;
        if orig.task != *task || orig.data != *data {
            bail!("original review changed since sync; no attachment made");
        }
        if data.get("cohort").and_then(Value::as_str) == Some("production") {
            let name = task
                .strip_prefix("legacy/production/")
                .unwrap_or(task.as_str());
            let cnt = counts.entry(name.to_string()).or_insert(0);
            *cnt = cnt.saturating_add(1);
            let file_name = format!("{name}-{cnt}.json");
            let wpath = root.join(&file_name);
            let ev_prefix = format!("{file_name} ");
            let ev_text = data.get("evidence").and_then(Value::as_str).unwrap_or("");
            if !ev_text.starts_with(&ev_prefix) {
                *missing
                    .entry("unlinked_production".to_string())
                    .or_insert(0) += 1;
                continue;
            }
            if data.get("tokens").is_none_or(Value::is_null) {
                *missing.entry("no_usage".to_string()).or_insert(0) += 1;
                continue;
            }
            let w = read_json_file(&wpath)?;
            for f in ["model", "effort", "complexity", "difficulty"] {
                if w.get(f) != data.get(f) {
                    bail!("worker disagrees with recorded '{f}'; no archive changes applied");
                }
            }
            let turns = w
                .get("usage")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let Some((inp, cached, out, has_cache)) = measured_usage_turns(turns)? else {
                bail!("missing or inconsistent token totals");
            };
            let total = inp
                .checked_add(out)
                .ok_or_else(|| anyhow!("token overflow"))?;
            if data.get("tokens").and_then(Value::as_u64) != Some(total) {
                bail!("missing or inconsistent token totals");
            }
            let w_digest = digest_value(&w)
                .map_err(|e| anyhow!("worker digest failed: {e}"))?
                .to_hex();
            let mut m = json!({
                "ref": key,
                "original": orig.seq.get(),
                "input_tokens": inp,
                "cached": if has_cache { json!(cached) } else { Value::Null },
                "fresh": if has_cache { json!(inp.saturating_sub(cached)) } else { Value::Null },
                "output_tokens": out,
                "worker_digest": w_digest,
            });
            if let (Some(st), Some(fin)) = (
                w.get("started").and_then(Value::as_str),
                w.get("finished").and_then(Value::as_str),
            ) && let (Some(st_s), Some(fin_s), Some(rev_s)) = (
                parse_rfc3339_epoch_secs(st),
                parse_rfc3339_epoch_secs(fin),
                data.get("reviewed")
                    .and_then(Value::as_str)
                    .and_then(parse_rfc3339_epoch_secs),
            ) && fin_s >= st_s
                && fin_s <= rev_s
                && let Some(obj) = m.as_object_mut()
            {
                obj.insert("started".to_string(), json!(st));
                obj.insert("finished".to_string(), json!(fin));
            }
            meters.insert(key.clone(), (task.clone(), m));
        }
    }

    let previous: BTreeMap<String, &EventRecord> = events
        .iter()
        .filter(|e| e.kind == "measurement")
        .map(|e| (e.request.clone(), e))
        .collect();
    let imports_vec: Vec<Value> = events
        .iter()
        .filter(|e| e.kind == "import")
        .map(|e| json!([e.seq.get(), e.data]))
        .collect();
    let meters_val = json!(meters);
    let token = digest_value(&json!([imports_vec, meters_val]))
        .map_err(|e| anyhow!("reconcile pin digest failed: {e}"))?
        .to_hex();

    if let Some(expected_pin) = pin
        && expected_pin != token
    {
        bail!("archive evidence changed; preview again");
    }

    let mut pending: Vec<(String, String, Value)> = Vec::new();
    for (key, (task, meter)) in &meters {
        let req = format!("measurement/v1/{key}");
        if let Some(prev) = previous.get(&req) {
            if prev.data != *meter {
                bail!("previously attached worker evidence changed; no changes applied");
            }
        } else {
            pending.push((req, task.clone(), meter.clone()));
        }
    }
    let expected_reqs: BTreeSet<String> = meters
        .keys()
        .map(|k| format!("measurement/v1/{k}"))
        .collect();
    if previous.keys().any(|k| !expected_reqs.contains(k)) {
        bail!("previously linked measurements missing; no changes applied");
    }

    let fresh_measured = meters
        .values()
        .filter(|(_, m)| m.get("fresh").is_some_and(|v| !v.is_null()))
        .count();
    let timed = meters
        .values()
        .filter(|(_, m)| m.get("started").is_some())
        .count();

    let mut result = json!({
        "pin": token,
        "eligible_for_pilot": false,
        "exclusions": missing,
        "reviewed": imports_vec.len(),
        "linked": meters.len(),
        "new_measurements": pending.len(),
        "fresh_measured": fresh_measured,
        "timed": timed,
    });

    if apply {
        if pin.is_none() {
            bail!("supply the evidence pin from preview");
        }
        let tx = db.transaction()?;
        let cur_latest = db.latest(project)?;
        let expected_latest = events.last().map_or(0, |e| e.seq.get());
        if cur_latest != expected_latest {
            bail!("ledger changed while reading sources; preview again");
        }
        for (req, task, meter) in &pending {
            db.append(project, task, "ledger", req, "measurement", meter)?;
        }
        let arch_key = format!("archive/v1/{token}");
        let snapshot_seq =
            if let Some(existing_arch) = events.iter().find(|e| e.request == arch_key) {
                existing_arch.seq.get()
            } else {
                db.append(
                    project,
                    "legacy/archive",
                    "ledger",
                    &arch_key,
                    "archive",
                    &json!({
                        "pin": token,
                        "exclusions": missing,
                    }),
                )?
            };
        tx.commit()?;
        if let Some(m) = result.as_object_mut() {
            m.insert("snapshot".to_string(), json!(snapshot_seq));
        }
    }

    Ok(result)
}

/// Computes the archive snapshot summary matching `hub_io.py:archive_snapshot`.
pub fn archive_snapshot_value(events: &[EventRecord]) -> Result<Value> {
    let Some(prev) = events.iter().rev().find(|e| e.kind == "archive") else {
        return Ok(json!({ "status": "no reconciled archive at this cutoff" }));
    };
    let cutoff = prev.seq.get();
    let slice: Vec<EventRecord> = events
        .iter()
        .filter(|e| e.seq.get() <= cutoff)
        .cloned()
        .collect();
    let attempts = project_raw_attempts(&slice)?;

    let mut totals = Map::new();
    for (cohort, label) in [
        (Cohort::Production, "production"),
        (Cohort::Matched, "matched"),
        (Cohort::Eligible, "eligible"),
        (Cohort::Historical, "historical"),
    ] {
        let orig: Vec<_> = attempts.iter().filter(|a| a.cohort == cohort).collect();
        let grp: Vec<_> = orig
            .iter()
            .copied()
            .filter(|a| a.extra.contains_key("worker_digest"))
            .collect();
        let timed = grp
            .iter()
            .filter(|a| a.extra.contains_key("started"))
            .count();
        let exact_u64 = |key: &str| -> Option<u64> {
            if grp.is_empty() {
                return None;
            }
            let mut sum = 0u64;
            for a in &grp {
                let v = if key == "tokens" {
                    a.tokens?
                } else if key == "fresh" {
                    a.fresh?
                } else {
                    a.extra.get(key)?.as_u64()?
                };
                sum = sum.checked_add(v)?;
            }
            Some(sum)
        };
        totals.insert(
            label.to_string(),
            json!({
                "reviewed": orig.len(),
                "measured": grp.len(),
                "timed": timed,
                "tokens": exact_u64("tokens"),
                "input_tokens": exact_u64("input_tokens"),
                "cached": exact_u64("cached"),
                "fresh": exact_u64("fresh"),
                "output_tokens": exact_u64("output_tokens"),
            }),
        );
    }

    let mut prod_tasks: BTreeMap<&str, Vec<_>> = BTreeMap::new();
    for a in &attempts {
        if a.cohort == Cohort::Production {
            prod_tasks.entry(a.task.as_str()).or_default().push(a);
        }
    }
    let mut retro_groups: BTreeMap<String, Vec<Vec<_>>> = BTreeMap::new();
    for h in prod_tasks.into_values() {
        let f = h[0];
        if f.complexity == 2 && f.difficulty == 2 && f.model == "gpt-6-luna" && f.effort == "low" {
            let grp = if f.family == "validation" {
                let dig = f.extra.get("digest").and_then(Value::as_str).unwrap_or("");
                let prefix = dig.get(..20).unwrap_or(dig);
                let bucket = if VALIDATION_SPLIT_SINGLE.contains(&prefix) {
                    "single"
                } else if VALIDATION_SPLIT_JOIN.contains(&prefix) {
                    "join"
                } else {
                    "unclassified"
                };
                format!("validation_{bucket}")
            } else {
                f.family.clone()
            };
            retro_groups.entry(grp).or_default().push(h);
        }
    }

    let mut retro = Map::new();
    for (grp, hs) in retro_groups {
        let mut accepted = 0u64;
        let mut calls = 0usize;
        let mut initial_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut all_tok: Option<u64> = Some(0);
        for h in &hs {
            calls += h.len();
            if h.last().is_some_and(|a| a.verdict == Some(Verdict::Pass)) {
                accepted += 1;
            }
            let init_v = h[0].verdict.map_or("unknown", Verdict::as_str).to_string();
            *initial_counts.entry(init_v).or_insert(0) += 1;
            for a in h {
                all_tok = match (all_tok, a.tokens) {
                    (Some(s), Some(t)) => s.checked_add(t),
                    _ => None,
                };
            }
        }
        let tpa = if accepted > 0 {
            all_tok.map(|t| t / accepted)
        } else {
            None
        };
        retro.insert(
            grp,
            json!({
                "tasks": hs.len(),
                "initial": initial_counts,
                "accepted": accepted,
                "calls": calls,
                "tokens": all_tok,
                "tokens_per_acceptance": tpa,
            }),
        );
    }

    Ok(json!({
        "snapshot": cutoff,
        "pin": prev.data.get("pin").cloned().unwrap_or(Value::Null),
        "totals": totals,
        "eligible_for_pilot": false,
        "exclusions": prev.data.get("exclusions").cloned().unwrap_or(json!({})),
        "retrospective_luna_low_2_2": retro,
    }))
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Counters {
    input: u64,
    cached: u64,
    output: u64,
    total: u64,
}

fn parse_session_counters(val: &Value) -> Result<Counters> {
    let obj = val
        .as_object()
        .ok_or_else(|| anyhow!("missing session token counter object"))?;
    let input = obj
        .get("input_tokens")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("missing input_tokens"))?;
    let cached = obj
        .get("cached_input_tokens")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("missing input cache counter"))?;
    let output = obj
        .get("output_tokens")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("missing output_tokens"))?;
    let total = obj
        .get("total_tokens")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("missing total_tokens"))?;
    if cached > input {
        bail!("cached_input_tokens exceeds input_tokens");
    }
    if input.checked_add(output) != Some(total) {
        bail!("total differs from input plus output");
    }
    Ok(Counters {
        input,
        cached,
        output,
        total,
    })
}

fn valid_label(v: Option<&Value>) -> String {
    let Some(s) = v.and_then(Value::as_str) else {
        return "unknown".to_string();
    };
    if !s.is_empty()
        && s.len() <= 80
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        s.to_string()
    } else {
        "unknown".to_string()
    }
}

/// Reads and turn-reconciles a saved Codex session JSONL file matching
/// `hub_io.py:session_usage_report`.
pub fn read_codex_session_file(
    path: &Path,
    expected_thread: Option<&str>,
    since_goal: bool,
    from_turn: Option<u64>,
    through_turn: Option<u64>,
    details: bool,
) -> Result<Value> {
    let is_jsonl = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
    if !is_jsonl || !path.is_file() {
        bail!("select one saved Codex session JSONL file");
    }

    let file = File::open(path)
        .with_context(|| format!("failed to open session file {}", path.display()))?;
    let reader = BufReader::new(file);

    struct RespRow {
        turn: u64,
        model: String,
        effort: String,
        fresh: u64,
        cached: u64,
        output: u64,
        resumed: bool,
    }

    let mut previous = Counters::default();
    let mut rows: Vec<RespRow> = Vec::new();
    let mut closes: BTreeMap<u64, &'static str> = BTreeMap::new();
    let mut goals: BTreeMap<i64, (usize, Option<u64>, u64, usize, usize)> = BTreeMap::new();
    let mut repeats: Vec<u64> = Vec::new();
    let mut compactions: Vec<(u64, usize)> = Vec::new();
    let mut started: BTreeSet<String> = BTreeSet::new();

    let mut identity: Option<String> = None;
    let mut active: Option<String> = None;
    let mut model = "unknown".to_string();
    let mut effort = "unknown".to_string();
    let mut turn = 0u64;
    let mut malformed = 0u64;
    let mut unmetered = 0u64;
    let mut after_compaction = false;

    for (idx, line_res) in reader.lines().enumerate() {
        let num = idx.saturating_add(1);
        let Ok(line) = line_res else {
            malformed += 1;
            continue;
        };
        let Ok(ev) = serde_json::from_str::<Value>(&line) else {
            malformed += 1;
            continue;
        };
        let Some(ev_obj) = ev.as_object() else {
            malformed += 1;
            continue;
        };
        let Some(kind) = ev_obj.get("type").and_then(Value::as_str) else {
            malformed += 1;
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
        let Some(data) = ev_obj.get("payload").and_then(Value::as_object) else {
            malformed += 1;
            continue;
        };

        match kind {
            "session_meta" => {
                let Some(id) = data
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    bail!("mixed or mismatched Codex session metadata");
                };
                if identity.is_some() || expected_thread.is_some_and(|exp| exp != id) {
                    bail!("mixed or mismatched Codex session metadata");
                }
                identity = Some(id.to_string());
            }
            "turn_context" => {
                if active.is_some()
                    && active.as_deref() == data.get("turn_id").and_then(Value::as_str)
                {
                    model = valid_label(data.get("model"));
                    effort = valid_label(data.get("effort"));
                }
            }
            "event_msg" => match data.get("type").and_then(Value::as_str) {
                Some("task_started") => {
                    let Some(new_id) = data
                        .get("turn_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        bail!("missing session header or overlapping turns at line {num}");
                    };
                    if identity.is_none() || started.contains(new_id) {
                        bail!("missing session header or overlapping turns at line {num}");
                    }
                    if active.is_some() {
                        closes.insert(turn, "interrupted");
                    }
                    started.insert(new_id.to_string());
                    active = Some(new_id.to_string());
                    turn = turn.saturating_add(1);
                    model = "unknown".to_string();
                    effort = "unknown".to_string();
                }
                Some(msg @ ("task_complete" | "turn_aborted")) => {
                    if active.is_none()
                        || data.get("turn_id").and_then(Value::as_str) != active.as_deref()
                    {
                        bail!("unmatched turn boundary at line {num}");
                    }
                    closes.insert(
                        turn,
                        if msg == "task_complete" {
                            "closed"
                        } else {
                            "aborted"
                        },
                    );
                    active = None;
                    if through_turn == Some(turn) {
                        break;
                    }
                }
                Some("thread_goal_updated") => {
                    if let Some(g) = data.get("goal").and_then(Value::as_object)
                        && let Some(created) = g.get("createdAt").and_then(Value::as_i64)
                    {
                        let used = g.get("tokensUsed").and_then(Value::as_u64);
                        let first_turn = if active.is_some() {
                            turn
                        } else {
                            turn.saturating_add(1)
                        };
                        goals.entry(created).or_insert((
                            rows.len(),
                            used,
                            first_turn,
                            repeats.len(),
                            compactions.len(),
                        ));
                    }
                }
                Some("token_count") => {
                    let Some(info) = data.get("info").and_then(Value::as_object) else {
                        unmetered += 1;
                        continue;
                    };
                    let total = parse_session_counters(
                        info.get("total_token_usage")
                            .ok_or_else(|| anyhow!("missing total_token_usage at line {num}"))?,
                    )?;
                    if total == previous {
                        repeats.push(turn);
                        continue;
                    }
                    let last = parse_session_counters(
                        info.get("last_token_usage")
                            .ok_or_else(|| anyhow!("missing last_token_usage at line {num}"))?,
                    )?;
                    let (Some(di), Some(dc), Some(do_), Some(dt)) = (
                        total.input.checked_sub(previous.input),
                        total.cached.checked_sub(previous.cached),
                        total.output.checked_sub(previous.output),
                        total.total.checked_sub(previous.total),
                    ) else {
                        bail!("counter gap, reset or missing turn at line {num}; usage unknown");
                    };
                    if active.is_none()
                        || di != last.input
                        || dc != last.cached
                        || do_ != last.output
                        || dt != last.total
                    {
                        bail!("counter gap, reset or missing turn at line {num}; usage unknown");
                    }
                    rows.push(RespRow {
                        turn,
                        model: model.clone(),
                        effort: effort.clone(),
                        fresh: di.saturating_sub(dc),
                        cached: dc,
                        output: do_,
                        resumed: after_compaction,
                    });
                    previous = total;
                    after_compaction = false;
                }
                _ => {}
            },
            _ => {}
        }
    }

    if malformed > 0 || unmetered > 0 {
        bail!("usage unknown; malformed lines {malformed}, readings without counters {unmetered}");
    }
    if let Some(tt) = through_turn
        && !closes.contains_key(&tt)
    {
        bail!("requested turn has not closed in this recording");
    }
    if identity.is_none() || rows.is_empty() {
        bail!("no reconciled Codex token readings; usage unknown");
    }

    let (offset, first, dup_count, comp_count) = if since_goal {
        if from_turn.is_some() || goals.is_empty() {
            bail!("use --since-goal only for a recorded goal with no --from-turn");
        }
        let Some((_, &(off, used, fst, pr, pc))) = goals.iter().next_back() else {
            bail!("no recorded goal");
        };
        if used != Some(0) {
            bail!("initial goal counter unavailable; select an explicit turn range");
        }
        (
            off,
            fst,
            repeats.len().saturating_sub(pr),
            compactions.len().saturating_sub(pc),
        )
    } else {
        let fst = from_turn.unwrap_or(1);
        let off = rows
            .iter()
            .position(|r| r.turn >= fst)
            .unwrap_or(rows.len());
        let dups = repeats.iter().filter(|&&t| t >= fst).count();
        let comps = compactions.iter().filter(|&&(_, i)| i >= off).count();
        (off, fst, dups, comps)
    };

    let interrupted: Vec<u64> = closes
        .iter()
        .filter_map(|(&t, &st)| (st == "interrupted").then_some(t))
        .collect();
    if let Some(&last_int) = interrupted.last()
        && first <= last_int
    {
        bail!(
            "missing closing event for turn {last_int}; usage unknown; select --from-turn {} or later",
            last_int.saturating_add(1)
        );
    }
    if offset >= rows.len() {
        bail!("no measured responses in the selected range");
    }

    #[derive(Default)]
    struct TurnAgg {
        responses: u64,
        fresh: u64,
        cached: u64,
        output: u64,
        resumed_responses: u64,
        resumed_fresh: u64,
    }

    let mut per_turn: BTreeMap<u64, TurnAgg> = BTreeMap::new();
    for t in first..=turn {
        per_turn.insert(t, TurnAgg::default());
    }
    let mut settings: BTreeMap<(String, String), u64> = BTreeMap::new();
    let mut total_agg = TurnAgg::default();
    let mut peak = 0u64;

    for r in &rows[offset..] {
        total_agg.responses = total_agg.responses.saturating_add(1);
        total_agg.fresh = total_agg.fresh.saturating_add(r.fresh);
        total_agg.cached = total_agg.cached.saturating_add(r.cached);
        total_agg.output = total_agg.output.saturating_add(r.output);
        if r.resumed {
            total_agg.resumed_responses = total_agg.resumed_responses.saturating_add(1);
            total_agg.resumed_fresh = total_agg.resumed_fresh.saturating_add(r.fresh);
        }
        peak = peak.max(r.fresh.saturating_add(r.cached));
        *settings
            .entry((r.model.clone(), r.effort.clone()))
            .or_insert(0) += 1;

        let ta = per_turn.entry(r.turn).or_default();
        ta.responses = ta.responses.saturating_add(1);
        ta.fresh = ta.fresh.saturating_add(r.fresh);
        ta.cached = ta.cached.saturating_add(r.cached);
        ta.output = ta.output.saturating_add(r.output);
        if r.resumed {
            ta.resumed_responses = ta.resumed_responses.saturating_add(1);
            ta.resumed_fresh = ta.resumed_fresh.saturating_add(r.fresh);
        }
    }

    let missing_turns: Vec<u64> = per_turn
        .iter()
        .filter_map(|(&t, agg)| (agg.responses == 0).then_some(t))
        .collect();
    if !missing_turns.is_empty() {
        bail!("turns without measured responses {missing_turns:?}; usage unknown");
    }

    let aborted = per_turn
        .keys()
        .filter(|t| closes.get(t) == Some(&"aborted"))
        .count();
    let settings_json: Vec<Value> = settings
        .into_iter()
        .map(|((m, e), c)| json!({ "model": m, "effort": e, "responses": c }))
        .collect();

    let mut summary = json!({
        "from_turn": first,
        "through_turn": turn,
        "since_goal": since_goal,
        "last_turn": closes.get(&turn).copied().unwrap_or("open"),
        "aborted": aborted,
        "duplicates": dup_count,
        "compactions": comp_count,
        "responses": total_agg.responses,
        "fresh": total_agg.fresh,
        "cached": total_agg.cached,
        "output": total_agg.output,
        "fresh_plus_output": total_agg.fresh.saturating_add(total_agg.output),
        "total": total_agg.fresh.saturating_add(total_agg.cached).saturating_add(total_agg.output),
        "resumed_responses": total_agg.resumed_responses,
        "resumed_fresh": total_agg.resumed_fresh,
        "peak_input": peak,
        "settings": settings_json,
    });

    if let Some(obj) = summary.as_object_mut() {
        if !interrupted.is_empty() {
            obj.insert("prior_interrupted_turns".to_string(), json!(interrupted));
        }
        if details {
            let turns_json: Vec<Value> = per_turn
                .into_iter()
                .map(|(t, v)| {
                    json!({
                        "turn": t,
                        "state": closes.get(&t).copied().unwrap_or("open"),
                        "responses": v.responses,
                        "fresh": v.fresh,
                        "cached": v.cached,
                        "output": v.output,
                        "fresh_plus_output": v.fresh.saturating_add(v.output),
                        "total": v.fresh.saturating_add(v.cached).saturating_add(v.output),
                        "resumed_responses": v.resumed_responses,
                        "resumed_fresh": v.resumed_fresh,
                    })
                })
                .collect();
            let mut resumptions = Vec::new();
            for i in offset..rows.len() {
                if rows[i].resumed {
                    let before_inp = if i > offset {
                        Some(rows[i - 1].fresh.saturating_add(rows[i - 1].cached))
                    } else {
                        None
                    };
                    resumptions.push(json!({
                        "turn": rows[i].turn,
                        "before_input": before_inp,
                        "fresh": rows[i].fresh,
                        "cached": rows[i].cached,
                    }));
                }
            }
            obj.insert("turns".to_string(), Value::Array(turns_json));
            obj.insert("resumptions".to_string(), Value::Array(resumptions));
        }
    }

    Ok(summary)
}

/// Attaches a closed session-usage snapshot as an idempotent `note` event referencing `attach_ref`.
pub fn attach_session_usage_note(
    db: &mut HubDb,
    project: &str,
    actor: &str,
    attach_ref: i64,
    summary: &Value,
) -> Result<Value> {
    if actor.trim().is_empty() || summary.get("last_turn").and_then(Value::as_str) == Some("open") {
        bail!(
            "identify the session and choose a closed --through-turn before attaching a snapshot"
        );
    }
    let from_t = summary
        .get("from_turn")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let thru_t = summary
        .get("through_turn")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let fresh = summary.get("fresh").and_then(Value::as_u64).unwrap_or(0);
    let cached = summary.get("cached").and_then(Value::as_u64).unwrap_or(0);
    let output = summary.get("output").and_then(Value::as_u64).unwrap_or(0);

    let mut agg = Map::new();
    if let Some(obj) = summary.as_object() {
        for (k, v) in obj {
            if k != "turns" && k != "resumptions" {
                agg.insert(k.clone(), v.clone());
            }
        }
    }
    let text = format!(
        "Turns {from_t}\u{2013}{thru_t}, {fresh} fresh, {cached} cached, {output} output. \
         Session observation only. Do not add overlapping snapshots or count as worker usage."
    );
    let data = json!({
        "ref": attach_ref,
        "method": "Codex session counters",
        "observation": text,
        "session_usage": agg,
    });
    let key_digest = digest_value(&json!([actor, data]))
        .map_err(|e| anyhow!("session-meter key digest failed: {e}"))?
        .to_hex();
    let note_seq = db.record(
        project,
        actor,
        &format!("session-meter/{key_digest}"),
        "note",
        &data,
    )?;
    let mut out = summary.clone();
    if let Some(obj) = out.as_object_mut() {
        obj.insert("note".to_string(), json!(note_seq));
    }
    Ok(out)
}
