//! Legacy ledger sync, archive reconciliation/snapshots, and Codex session JSONL metering matching `hub_io.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use crate::longhorizen_core::canonical_json::digest_value;
use crate::longhorizen_core::ledger::{EventRecord, parse_rfc3339_epoch_secs};
use crate::longhorizen_core::session_meter::{SessionMeterOpts, parse_codex_session_lines};
use crate::longhorizen_core::types::{Cohort, Verdict};
use crate::longhorizen_core::util::JsonExt;
use serde_json::{Map, Value, json};

use crate::longhorizen_store::db::{HubDb, project_raw_attempts};
use crate::longhorizen_store::util::read_json_bom;

const REVIEW_LABELS: &[&str] = &["operation", "role", "sources", "risk"];
const IMPORT_FIELDS: &[&str] = &[
    "family", "complexity", "difficulty", "model", "effort", "tokens",
    "evidence", "reviewed", "estimated_pass", "assigned_at", "reason",
];
const VALIDATION_SPLIT_SINGLE: &[&str] = &[
    "a26cc025e7770fe2f138", "deff88eedef59add5008", "7062fa113f3da657248e",
    "b1917354888a42059dfd", "09b8b2612e44a8f9393e", "2904535d171f4cc906c8",
];
const VALIDATION_SPLIT_JOIN: &[&str] = &[
    "7185088f7134244f2dd6", "4641db939c4735d38df6", "cec7a7236dd495d157c7",
    "30f375904dfd8d976e95", "4dd441ac081046d84809",
];

fn read_jsonl_file(path: &Path) -> Result<Vec<Value>> {
    if !path.exists() { return Ok(Vec::new()); }
    fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).with_context(|| format!("invalid JSONL line in {}", path.display())))
        .collect()
}

fn is_safe_task_segment(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains("..")
        && !name.contains(['/', '\\', ':', '\0'])
}

fn imported_rows(root: &Path) -> Result<Vec<(String, String, Value)>> {
    let rows = read_jsonl_file(&root.join("reviews.jsonl"))?;
    let (mut task_seq, mut out) = (BTreeMap::<String, usize>::new(), Vec::with_capacity(rows.len()));
    for (i, r) in rows.iter().enumerate() {
        let obj = r.as_object().ok_or_else(|| anyhow!("reviews.jsonl row {i} must be an object"))?;
        let task_name = obj.opt_str("task").ok_or_else(|| anyhow!("reviews.jsonl row {i} missing task"))?;
        if !is_safe_task_segment(task_name) {
            bail!("reviews.jsonl row {i} has unsafe task name");
        }
        let count = task_seq.entry(task_name.into()).or_insert(0);
        *count = count.saturating_add(1);
        let worker_file = root.join(format!("{task_name}-{count}.json"));
        let worker_val = worker_file.is_file().then(|| read_json_bom(&worker_file)).transpose()?;

        let mut data: Map<String, Value> = IMPORT_FIELDS
            .iter()
            .map(|&k| (k.into(), obj.get(k).cloned().unwrap_or(Value::Null)))
            .collect();
        for &k in REVIEW_LABELS {
            if let Some(v) = obj.get(k) {
                if worker_val.as_ref().and_then(Value::as_object).is_some_and(|w| w.get(k) != Some(v)) {
                    bail!("{} disagrees on classification field '{k}'", worker_file.display());
                }
                data.insert(k.into(), v.clone());
            }
        }
        let w_get = |k: &str| worker_val.as_ref().and_then(|w| w.get(k)).cloned().unwrap_or(Value::Null);
        data.insert("cohort".into(), json!("production"));
        data.insert("state".into(), json!("reviewed"));
        data.insert("verdict".into(), obj.get("outcome").cloned().unwrap_or(Value::Null));
        data.insert("seconds".into(), w_get("seconds"));
        data.insert("profile".into(), w_get("profile"));
        data.insert("digest".into(), Value::String(digest_value(r).map_err(|e| anyhow!("{e}"))?.to_hex()));
        if let Some(recheck) = obj.opt_str("environment_recheck") {
            data.insert("recheck".into(), json!(format!("production/{recheck}")));
        }
        out.push((format!("production/{i}"), format!("legacy/production/{task_name}"), Value::Object(data)));
    }
    Ok(out)
}

/// Synchronizes legacy `reviews.jsonl` rows into project `"longhorizen"` inside a single transaction.
pub fn sync_legacy(db: &mut HubDb, root: &Path) -> Result<Value> {
    let rows = imported_rows(root)?;
    if rows.is_empty() { bail!("empty trial snapshot"); }
    let tx = db.transaction()?;
    let existing: BTreeMap<String, EventRecord> = db
        .history("longhorizen", None, None)?
        .into_iter()
        .filter(|ev| ev.kind == "import")
        .map(|ev| (ev.request.clone(), ev))
        .collect();
    let source_keys: BTreeSet<&str> = rows.iter().map(|(k, _, _)| k.as_str()).collect();
    if existing.keys().any(|k| !source_keys.contains(k.as_str())) {
        bail!("source is missing previous trials; sync from the main folder");
    }
    let (mut added, mut by_cohort) = (0usize, BTreeMap::<String, usize>::new());
    for (key, task, data) in &rows {
        *by_cohort.entry(data.opt_str("cohort").unwrap_or("unknown").into()).or_insert(0) += 1;
        if let Some(prev) = existing.get(key) {
            if prev.task != *task || prev.data != *data { bail!("historical source changed at {key}; import rolled back"); }
            continue;
        }
        db.append("longhorizen", task, "ledger", key, "import", data)?;
        added += 1;
    }
    tx.commit()?;
    Ok(json!({ "added": added, "unchanged": rows.len().saturating_sub(added), "reviewed": by_cohort }))
}

fn measured_usage_turns(turns: &[Value]) -> Result<Option<(u64, u64, u64, bool)>> {
    if turns.is_empty() { return Ok(None); }
    let (mut inp, mut cached, mut out, mut all_cache) = (0u64, 0u64, 0u64, true);
    for t in turns {
        let Some(obj) = t.as_object() else { return Ok(None); };
        let ti = obj.u64("input_tokens").ok_or_else(|| anyhow!("missing input_tokens"))?;
        let to = obj.u64("output_tokens").ok_or_else(|| anyhow!("missing output_tokens"))?;
        let tc = match obj.get("cached_input_tokens") {
            Some(v) => v.as_u64().ok_or_else(|| anyhow!("invalid cached_input_tokens"))?,
            None => { all_cache = false; 0 }
        };
        if tc > ti { bail!("cached_input_tokens exceeds input_tokens"); }
        inp = inp.checked_add(ti).ok_or_else(|| anyhow!("token overflow"))?;
        cached = cached.checked_add(tc).ok_or_else(|| anyhow!("token overflow"))?;
        out = out.checked_add(to).ok_or_else(|| anyhow!("token overflow"))?;
    }
    Ok(Some((inp, cached, out, all_cache)))
}

/// Previews or applies legacy archive reconciliation for `project` (`"longhorizen"`).
pub fn reconcile_legacy(db: &mut HubDb, project: &str, source: Option<&Path>, pin: Option<&str>, apply: bool) -> Result<Value> {
    if project != "longhorizen" { bail!("the original trial archive belongs to longhorizen"); }
    let root = match source {
        Some(p) => fs::canonicalize(p).with_context(|| format!("failed to resolve source {}", p.display()))?,
        None => std::env::current_dir().context("failed to determine working directory")?,
    };
    let events = db.history(project, None, None)?;
    let src_rows = imported_rows(&root)?;
    let originals: BTreeMap<&str, &EventRecord> = events.iter().filter(|e| e.kind == "import").map(|e| (e.request.as_str(), e)).collect();
    let src_keys: BTreeSet<&str> = src_rows.iter().map(|(k, _, _)| k.as_str()).collect();
    if src_rows.is_empty() || originals.len() != src_keys.len() || originals.keys().any(|k| !src_keys.contains(k)) {
        bail!("source differs from synced scope; use the matching main folder and sync first");
    }

    let (mut counts, mut missing, mut meters) = (BTreeMap::<String, usize>::new(), BTreeMap::<String, usize>::new(), BTreeMap::<String, (String, Value)>::new());
    for (key, task, data) in &src_rows {
        let orig = originals.get(key.as_str()).ok_or_else(|| anyhow!("missing original import {key}"))?;
        if orig.task != *task || orig.data != *data { bail!("original review changed since sync; no attachment made"); }
        if data.opt_str("cohort") != Some("production") { continue; }
        let name = task.strip_prefix("legacy/production/").unwrap_or(task);
        if !is_safe_task_segment(name) {
            bail!("unsafe legacy task name in archive");
        }
        let cnt = counts.entry(name.into()).or_insert(0);
        *cnt = cnt.saturating_add(1);
        let file_name = format!("{name}-{cnt}.json");
        if !data.str("evidence").starts_with(&format!("{file_name} ")) { *missing.entry("unlinked_production".into()).or_insert(0) += 1; continue; }
        if data.get("tokens").is_none_or(Value::is_null) { *missing.entry("no_usage".into()).or_insert(0) += 1; continue; }
        let w = read_json_bom(&root.join(&file_name))?;
        for f in ["model", "effort", "complexity", "difficulty"] {
            if w.get(f) != data.get(f) { bail!("worker disagrees with recorded '{f}'; no archive changes applied"); }
        }
        let turns = w.get("usage").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        let Some((inp, cached, out, has_cache)) = measured_usage_turns(turns)? else { bail!("missing or inconsistent token totals"); };
        if data.u64("tokens") != inp.checked_add(out) { bail!("missing or inconsistent token totals"); }
        let mut m = json!({
            "ref": key, "original": orig.seq.get(), "input_tokens": inp,
            "cached": if has_cache { json!(cached) } else { Value::Null },
            "fresh": if has_cache { json!(inp.saturating_sub(cached)) } else { Value::Null },
            "output_tokens": out, "worker_digest": digest_value(&w).map_err(|e| anyhow!("{e}"))?.to_hex(),
        });
        if let (Some(st), Some(fin)) = (w.opt_str("started"), w.opt_str("finished")) {
            if let (Some(st_s), Some(fin_s), Some(rev_s)) = (
                parse_rfc3339_epoch_secs(st), parse_rfc3339_epoch_secs(fin), data.opt_str("reviewed").and_then(parse_rfc3339_epoch_secs),
            ) {
                if let Some(obj) = m.as_object_mut().filter(|_| fin_s >= st_s && fin_s <= rev_s) {
                    obj.insert("started".into(), json!(st));
                    obj.insert("finished".into(), json!(fin));
                }
            }
        }
        meters.insert(key.clone(), (task.clone(), m));
    }

    let previous: BTreeMap<&str, &EventRecord> = events.iter().filter(|e| e.kind == "measurement").map(|e| (e.request.as_str(), e)).collect();
    let imports_vec: Vec<Value> = events.iter().filter(|e| e.kind == "import").map(|e| json!([e.seq.get(), e.data])).collect();
    let token = digest_value(&json!([imports_vec, meters])).map_err(|e| anyhow!("{e}"))?.to_hex();
    if pin.is_some_and(|p| p != token) { bail!("archive evidence changed; preview again"); }

    let mut pending = Vec::new();
    for (key, (task, meter)) in &meters {
        let req = format!("measurement/v1/{key}");
        if let Some(prev) = previous.get(req.as_str()) {
            if prev.data != *meter { bail!("previously attached worker evidence changed; no changes applied"); }
        } else {
            pending.push((req, task.clone(), meter.clone()));
        }
    }
    let expected_reqs: BTreeSet<String> = meters.keys().map(|k| format!("measurement/v1/{k}")).collect();
    if previous.keys().any(|k| !expected_reqs.contains(*k)) { bail!("previously linked measurements missing; no changes applied"); }

    let mut result = json!({
        "pin": token, "eligible_for_pilot": false, "exclusions": missing,
        "reviewed": imports_vec.len(), "linked": meters.len(), "new_measurements": pending.len(),
        "fresh_measured": meters.values().filter(|x| x.1.get("fresh").is_some_and(|v| !v.is_null())).count(),
        "timed": meters.values().filter(|x| x.1.get("started").is_some()).count(),
    });
    if apply {
        if pin.is_none() { bail!("supply the evidence pin from preview"); }
        let tx = db.transaction()?;
        if db.latest(project)? != events.last().map_or(0, |e| e.seq.get()) { bail!("ledger changed while reading sources; preview again"); }
        for (req, task, meter) in &pending { db.append(project, task, "ledger", req, "measurement", meter)?; }
        let arch_key = format!("archive/v1/{token}");
        let snap_seq = match events.iter().find(|e| e.request == arch_key) {
            Some(e) => e.seq.get(),
            None => db.append(project, "legacy/archive", "ledger", &arch_key, "archive", &json!({ "pin": token, "exclusions": missing }))?,
        };
        tx.commit()?;
        if let Some(m) = result.as_object_mut() { m.insert("snapshot".into(), json!(snap_seq)); }
    }
    Ok(result)
}

/// Computes the archive snapshot summary matching `hub_io.py:archive_snapshot`.
pub fn archive_snapshot_value(events: &[EventRecord]) -> Result<Value> {
    let Some(prev) = events.iter().rev().find(|e| e.kind == "archive") else {
        return Ok(json!({ "status": "no reconciled archive at this cutoff" }));
    };
    let cutoff = prev.seq.get();
    let slice: Vec<EventRecord> = events.iter().filter(|e| e.seq.get() <= cutoff).cloned().collect();
    let attempts = project_raw_attempts(&slice)?;

    let mut totals = Map::new();
    for (cohort, label) in [(Cohort::Production, "production"), (Cohort::Matched, "matched"), (Cohort::Eligible, "eligible"), (Cohort::Historical, "historical")] {
        let orig: Vec<_> = attempts.iter().filter(|a| a.cohort == cohort).collect();
        let grp: Vec<_> = orig.iter().copied().filter(|a| a.extra.contains_key("worker_digest")).collect();
        let exact = |k: &str| -> Option<u64> {
            (!grp.is_empty()).then_some(())?;
            grp.iter().try_fold(0u64, |s, a| s.checked_add(match k { "tokens" => a.tokens?, "fresh" => a.fresh?, o => a.extra.u64(o)? }))
        };
        totals.insert(label.into(), json!({
            "reviewed": orig.len(), "measured": grp.len(),
            "timed": grp.iter().filter(|a| a.extra.contains_key("started")).count(),
            "tokens": exact("tokens"), "input_tokens": exact("input_tokens"),
            "cached": exact("cached"), "fresh": exact("fresh"), "output_tokens": exact("output_tokens"),
        }));
    }

    let mut prod_tasks: BTreeMap<&str, Vec<_>> = BTreeMap::new();
    for a in attempts.iter().filter(|a| a.cohort == Cohort::Production) { prod_tasks.entry(a.task.as_str()).or_default().push(a); }
    let mut retro_groups: BTreeMap<String, Vec<Vec<_>>> = BTreeMap::new();
    for h in prod_tasks.into_values() {
        let f = h[0];
        if f.complexity() == 2 && f.difficulty() == 2 && f.model == "gpt-6-luna" && f.effort == "low" {
            let fam = f.family();
            let grp = if fam == "validation" {
                let d = f.extra.str("digest");
                let p = d.get(..20).unwrap_or(d);
                let b = if VALIDATION_SPLIT_SINGLE.contains(&p) { "single" } else if VALIDATION_SPLIT_JOIN.contains(&p) { "join" } else { "unclassified" };
                format!("validation_{b}")
            } else {
                fam.to_owned()
            };
            retro_groups.entry(grp).or_default().push(h);
        }
    }
    let mut retro = Map::new();
    for (grp, hs) in retro_groups {
        let (mut accepted, mut calls, mut init_counts, mut all_tok) = (0u64, 0usize, BTreeMap::new(), Some(0u64));
        for h in &hs {
            calls += h.len();
            if h.last().is_some_and(|a| a.verdict == Some(Verdict::Pass)) { accepted += 1; }
            *init_counts.entry(h[0].verdict.map_or("unknown", Verdict::as_str).to_string()).or_insert(0usize) += 1;
            for a in h { all_tok = all_tok.zip(a.tokens).and_then(|(s, t)| s.checked_add(t)); }
        }
        retro.insert(grp, json!({
            "tasks": hs.len(), "initial": init_counts, "accepted": accepted, "calls": calls,
            "tokens": all_tok, "tokens_per_acceptance": (accepted > 0).then(|| all_tok.map(|t| t / accepted)).flatten(),
        }));
    }
    Ok(json!({
        "snapshot": cutoff, "pin": prev.data.get("pin").cloned().unwrap_or(Value::Null), "totals": totals,
        "eligible_for_pilot": false, "exclusions": prev.data.get("exclusions").cloned().unwrap_or_else(|| json!({})),
        "retrospective_luna_low_2_2": retro,
    }))
}

/// Reads and turn-reconciles a saved Codex session JSONL file matching `hub_io.py:session_usage_report`.
pub fn read_codex_session_file(
    path: &Path,
    expected_thread: Option<&str>,
    since_goal: bool,
    from_turn: Option<u64>,
    through_turn: Option<u64>,
    details: bool,
) -> Result<Value> {
    if !path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("jsonl")) || !path.is_file() {
        bail!("select one saved Codex session JSONL file");
    }
    let text = fs::read_to_string(path).with_context(|| format!("failed to read session file {}", path.display()))?;
    let lines: Vec<&str> = text.lines().collect();
    let opts = SessionMeterOpts { expected_thread: expected_thread.map(str::to_owned), since_goal, from_turn, through_turn, details };
    let mut val = serde_json::to_value(&parse_codex_session_lines(&lines, &opts).map_err(|e| anyhow!("{e}"))?)?;
    if let Some(obj) = val.as_object_mut() {
        obj.remove("thread_id");
        for k in ["prior_interrupted_turns", "turns", "resumptions"] {
            if obj.get(k).is_some_and(Value::is_null) { obj.remove(k); }
        }
    }
    Ok(val)
}

/// Attaches a closed session-usage snapshot as an idempotent `note` event referencing `attach_ref`.
pub fn attach_session_usage_note(db: &mut HubDb, project: &str, actor: &str, attach_ref: i64, summary: &Value) -> Result<Value> {
    if actor.trim().is_empty() || summary.opt_str("last_turn") == Some("open") {
        bail!("identify the session and choose a closed --through-turn before attaching a snapshot");
    }
    let agg: Map<String, Value> = summary.as_object().map(|o| {
        o.iter().filter(|(k, _)| !matches!(k.as_str(), "turns" | "resumptions")).map(|(k, v)| (k.clone(), v.clone())).collect()
    }).unwrap_or_default();
    let text = format!(
        "Turns {}\u{2013}{}, {} fresh, {} cached, {} output. \
         Session observation only. Do not add overlapping snapshots or count as worker usage.",
        summary.u64("from_turn").unwrap_or(0), summary.u64("through_turn").unwrap_or(0),
        summary.u64("fresh").unwrap_or(0), summary.u64("cached").unwrap_or(0), summary.u64("output").unwrap_or(0),
    );
    let data = json!({ "ref": attach_ref, "method": "Codex session counters", "observation": text, "session_usage": agg });
    let key = format!("session-meter/{}", digest_value(&json!([actor, data])).map_err(|e| anyhow!("{e}"))?.to_hex());
    let note_seq = db.record(project, actor, &key, "note", &data)?;
    let mut out = summary.clone();
    if let Some(obj) = out.as_object_mut() { obj.insert("note".into(), json!(note_seq)); }
    Ok(out)
}
