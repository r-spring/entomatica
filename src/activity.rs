//! Small observed summaries beside a task and offline helper checks: F172 (activity strip,
//! context cue, child lanes), F12 (partial streaming reply from transcript tail), F83 (helper
//! receipts list/read/replay & fixture regression), and F106 (prompt outcome report + tombstones).
//!
//! Adapted from `src/activity-summary.ts`, `src/helper-receipt.ts`, and `src/efficiency.ts`
//! (r-spring/entomatical `development/entomatica` at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
//! GNU GPL version 3).
use crate::transcripts::ContextBudgetCue;
use crate::util::fsx::read_tail_bytes;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

// ---- F172: activity strip, context summary, child lanes

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventPoint { pub at: i64, pub error: bool }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityBucket { pub start: i64, pub end: i64, pub count: u32, pub errors: u32, pub intensity: u8 }

pub fn activity_strip(events: &[EventPoint], bucket_secs: i64, max_buckets: usize) -> Vec<ActivityBucket> {
    if events.is_empty() || bucket_secs <= 0 || max_buckets == 0 { return Vec::new(); }
    let slot = |at: i64| at.div_euclid(bucket_secs);
    let (first, last) = events.iter().fold((i64::MAX, i64::MIN), |(lo, hi), e| { let s = slot(e.at); (lo.min(s), hi.max(s)) });
    let shown = usize::try_from(last.saturating_sub(first).saturating_add(1)).unwrap_or(usize::MAX).min(max_buckets);
    let from = last - (shown as i64 - 1);
    let mut buckets: Vec<ActivityBucket> = (0..shown).map(|i| {
        let start = (from + i as i64).saturating_mul(bucket_secs);
        ActivityBucket { start, end: start.saturating_add(bucket_secs), count: 0, errors: 0, intensity: 0 }
    }).collect();
    for e in events {
        let at = slot(e.at);
        if at >= from {
            let b = &mut buckets[(at - from) as usize];
            b.count = b.count.saturating_add(1);
            if e.error { b.errors = b.errors.saturating_add(1); }
        }
    }
    let peak = buckets.iter().map(|b| b.count).max().unwrap_or(0);
    if peak > 0 {
        for b in &mut buckets { if b.count > 0 { b.intensity = (u64::from(b.count) * 4).div_ceil(u64::from(peak)).clamp(1, 4) as u8; } }
    }
    buckets
}

pub const FALLBACK_WARM_TOKENS: u64 = crate::transcripts::CONTEXT_WARM_TOKENS;
pub const FALLBACK_HOT_TOKENS: u64 = crate::transcripts::CONTEXT_HOT_TOKENS;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSummary { pub used_tokens: u64, pub limit_tokens: Option<u64>, pub percent: Option<u8>, pub cue: String }

pub fn context_summary(used: u64, limit: Option<u64>) -> ContextSummary {
    let limit = limit.filter(|&l| l > 0);
    let (percent, cue) = ContextBudgetCue::evaluate(used, limit);
    let cue = match cue { ContextBudgetCue::Normal => "normal", ContextBudgetCue::Warm => "warm", ContextBudgetCue::Hot => "hot" };
    ContextSummary { used_tokens: used, limit_tokens: limit, percent, cue: cue.to_owned() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildTask<'a> { pub id: u32, pub parent: Option<u32>, pub title: &'a str, pub state: &'a str, pub group: &'a str, pub line: &'a str }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildLane { pub id: u32, pub title: String, pub state: String, pub group: String, pub line: String }

pub fn child_lanes(tasks: &[ChildTask<'_>], parent_id: u32) -> Vec<ChildLane> {
    let mut lanes: Vec<_> = tasks.iter().filter(|t| t.parent == Some(parent_id) && t.id != parent_id)
        .map(|t| ChildLane { id: t.id, title: t.title.to_owned(), state: t.state.to_owned(), group: t.group.to_owned(), line: t.line.to_owned() }).collect();
    lanes.sort_by_key(|l| l.id);
    lanes.dedup_by_key(|l| l.id);
    lanes
}

// ---- F12: partial streaming reply

pub const PARTIAL_TAIL_BYTES: u64 = 256 * 1024;
const MAX_RECEIPT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_LISTED_RECEIPTS: usize = 500;
enum Found { Whole(String), Delta(String) }

fn maybe_reply_or_turn_line(line: &str) -> bool {
    const HINTS: [&str; 8] = ["assistant", "agent_message", "delta", "message", "user", "USER_INPUT", "turn_started", "task_started"];
    HINTS.iter().any(|h| line.contains(h))
}

fn is_user_turn_boundary(rec: &Value) -> bool {
    let kind = rec["type"].as_str().unwrap_or("");
    if kind == "USER_INPUT" || kind == "turn_started" { return true; }
    if kind == "event_msg"
        && matches!(rec["payload"]["type"].as_str(), Some("user_message" | "task_started"))
    {
        return true;
    }
    if kind == "response_item" && rec["payload"]["type"] == "message" && rec["payload"]["role"] == "user" {
        let text = joined_texts(&rec["payload"]["content"]).unwrap_or_default();
        let trimmed = text.trim_start();
        return !trimmed.starts_with("# AGENTS.md instructions") && !trimmed.starts_with("<environment_context>");
    }
    let (role, msg_role) = (rec["role"].as_str().unwrap_or(""), rec["message"]["role"].as_str().unwrap_or(""));
    if kind == "user" || role == "user" || msg_role == "user" {
        if rec["isMeta"] == true { return false; }
        let content = if rec["message"].is_object() { &rec["message"]["content"] } else { &rec["content"] };
        if content.as_array().is_some_and(|items| items.iter().any(|i| i["type"] == "tool_result")) {
            return false;
        }
        if joined_texts(content).is_some_and(|t| t.trim_start().starts_with("<task-notification>")) {
            return false;
        }
        return true;
    }
    false
}

pub fn partial_reply(transcript_path: &Path, max_chars: usize) -> Option<String> {
    partial_reply_bounded(transcript_path, max_chars, PARTIAL_TAIL_BYTES as usize)
}

pub(crate) fn partial_reply_bounded(transcript_path: &Path, max_chars: usize, tail_bytes: usize) -> Option<String> {
    if max_chars == 0 || tail_bytes == 0 { return None; }
    let (bytes, on_boundary) = read_tail_bytes(transcript_path, tail_bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    if !on_boundary && !lines.is_empty() { lines.remove(0); }
    let mut deltas = Vec::new();
    for line in lines.iter().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !maybe_reply_or_turn_line(trimmed) { continue; }
        let Ok(rec) = serde_json::from_str::<Value>(trimmed) else { continue };
        if is_user_turn_boundary(&rec) { break; }
        match assistant_text(&rec) {
            Some(Found::Delta(p)) => deltas.push(p),
            Some(Found::Whole(w)) if deltas.is_empty() => if !w.trim().is_empty() { return clip_tail(&w, max_chars); },
            Some(Found::Whole(_)) => break,
            None => {}
        }
    }
    if deltas.is_empty() { return None; }
    deltas.reverse();
    clip_tail(&deltas.concat(), max_chars)
}

fn joined_texts(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => {
            let parts: Vec<&str> = items.iter().filter(|i| matches!(i["type"].as_str().unwrap_or("text"), "text" | "output_text")).filter_map(|i| i["text"].as_str()).collect();
            (!parts.is_empty()).then(|| parts.join(""))
        }
        _ => None,
    }
}

fn assistant_text(rec: &Value) -> Option<Found> {
    let kind = rec["type"].as_str().unwrap_or("");
    if rec["message"].is_object() && (kind == "assistant" || rec["message"]["role"] == "assistant") {
        return joined_texts(&rec["message"]["content"]).map(Found::Whole);
    }
    if rec["payload"].is_object() {
        let p = &rec["payload"];
        let pk = p["type"].as_str().unwrap_or("");
        return if pk == "message" && p["role"] == "assistant" { joined_texts(&p["content"]).map(Found::Whole) }
        else if pk == "agent_message" { p["message"].as_str().map(|s| Found::Whole(s.to_owned())) }
        else if pk.ends_with("delta") { p["delta"].as_str().map(|s| Found::Delta(s.to_owned())) }
        else { None };
    }
    let role = rec["role"].as_str().unwrap_or("");
    let assistant = role == "assistant" || (!matches!(role, "user" | "system" | "tool")
        && (kind.contains("assistant") || kind == "agent_message" || (kind.contains("message") && !kind.contains("user") && !kind.contains("system"))));
    if !assistant { return None; }
    if let Some(d) = rec["delta"].as_str().or_else(|| rec["delta"]["text"].as_str()) { return Some(Found::Delta(d.to_owned())); }
    joined_texts(&rec["content"]).or_else(|| rec["text"].as_str().or_else(|| rec["output_text"].as_str()).or_else(|| rec["message"].as_str()).map(str::to_owned)).map(Found::Whole)
}

fn clip_tail(text: &str, max_chars: usize) -> Option<String> {
    let text = text.trim();
    if text.is_empty() { return None; }
    let count = text.chars().count();
    if count <= max_chars { return Some(text.to_owned()); }
    Some(format!("…{}", text.chars().skip(count - (max_chars - 1)).collect::<String>().trim_start()))
}

// ---- F83: helper receipts, offline replay, fixture regression

pub const RECEIPTS_SUBDIR: &str = "helpers";
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptSummary { pub name: String, pub kind: String, pub outcome: String, pub provider: String, pub model: String, pub started: i64, pub bytes: u64 }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayResult { pub name: String, pub kind: String, pub outcome: String, pub output_checked: bool, pub valid: bool, pub problems: Vec<String> }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegressionFailure { pub file: String, pub name: String, pub reason: String }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegressionReport { pub total: u32, pub passed: u32, pub failed: u32, pub failures: Vec<RegressionFailure> }

fn is_receipt_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains("..") && !name.contains(['/', '\\', ':', '\0']) && name.len() > ".json".len() && name.ends_with(".json")
}

pub fn list_receipts(state_dir: &Path) -> Result<Vec<ReceiptSummary>> {
    let dir = state_dir.join(RECEIPTS_SUBDIR);
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("Could not read {}", dir.display())),
    };
    let mut candidates = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if !is_receipt_name(&name) || !entry.file_type()?.is_file() { continue; }
        let meta = entry.metadata().ok();
        let bytes = meta.as_ref().map_or(0, |m| m.len());
        let mtime = meta.and_then(|m| m.modified().ok());
        candidates.push((mtime, name, entry.path(), bytes));
    }
    if candidates.len() > MAX_LISTED_RECEIPTS {
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        candidates.truncate(MAX_LISTED_RECEIPTS);
    }
    let mut found = Vec::with_capacity(candidates.len());
    for (_, name, path, bytes) in candidates {
        if bytes > MAX_RECEIPT_BYTES {
            found.push(ReceiptSummary { name, kind: "too_large".to_owned(), outcome: String::new(), provider: String::new(), model: String::new(), started: 0, bytes });
            continue;
        }
        let parsed = fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let s = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_owned();
        found.push(match parsed {
            Some(v) if v.is_object() => ReceiptSummary { kind: s(&v, "kind"), outcome: s(&v, "outcome"), provider: s(&v, "provider"), model: s(&v, "model"), started: v["started"].as_i64().unwrap_or(0), name, bytes },
            _ => ReceiptSummary { name, kind: "unreadable".to_owned(), outcome: String::new(), provider: String::new(), model: String::new(), started: 0, bytes },
        });
    }
    found.sort_by(|a, b| b.started.cmp(&a.started).then_with(|| b.name.cmp(&a.name)));
    Ok(found)
}

pub fn read_receipt(state_dir: &Path, name: &str) -> Result<Value> {
    ensure!(is_receipt_name(name), "Not a receipt name: {name:?}");
    let dir = state_dir.join(RECEIPTS_SUBDIR);
    let real_dir = dir.canonicalize().with_context(|| format!("No receipts folder at {}", dir.display()))?;
    let real = dir.join(name).canonicalize().with_context(|| format!("No receipt {name}"))?;
    ensure!(real.starts_with(&real_dir) && real.parent() == Some(real_dir.as_path()), "The receipt {name} is outside {}", dir.display());
    ensure!(real.is_file(), "The receipt {name} is not a file");
    let len = fs::metadata(&real).with_context(|| format!("Could not stat the receipt {name}"))?.len();
    ensure!(len <= MAX_RECEIPT_BYTES, "The receipt {name} is too large ({len} bytes)");
    let value: Value = serde_json::from_str(&fs::read_to_string(&real).with_context(|| format!("Could not read the receipt {name}"))?).with_context(|| format!("The receipt {name} is not JSON"))?;
    ensure!(value.is_object(), "The receipt {name} is not a JSON object");
    Ok(value)
}

pub fn replay_receipt(state_dir: &Path, name: &str) -> Result<ReplayResult> {
    let r = read_receipt(state_dir, name)?;
    let (mut problems, kind, outcome) = (Vec::new(), r["kind"].as_str().unwrap_or("").to_owned(), r["outcome"].as_str().unwrap_or("").to_owned());
    if !matches!(kind.as_str(), "title" | "refine") { problems.push(format!("kind {kind:?} is neither title nor refine")); }
    if r["sent"].as_str().or_else(|| r["prompt"].as_str()).unwrap_or("").trim().is_empty() { problems.push("nothing sent is recorded (no sent or prompt)".to_owned()); }
    let mut output_checked = false;
    match outcome.as_str() {
        "" => problems.push("no outcome".to_owned()),
        "running" => problems.push("the call never finished: its outcome is still running".to_owned()),
        "answered" | "kept" | "done" | "ok" => {
            output_checked = true;
            match receipt_output(&kind, &r) {
                Some(out) => problems.extend(validate_output(&kind, &out)),
                None => problems.push("an answered call kept no answer".to_owned()),
            }
        }
        _ if r["error"].as_str().is_none_or(|e| e.trim().is_empty()) => problems.push(format!("outcome {outcome} gives no error")),
        _ => {}
    }
    Ok(ReplayResult { name: name.to_owned(), kind, outcome, output_checked, valid: problems.is_empty(), problems })
}

fn receipt_output(kind: &str, r: &Value) -> Option<Value> {
    if let Some(o) = r.get("output").filter(|v| !v.is_null()) { return Some(o.clone()); }
    match kind {
        "title" => match r.get("title")? { Value::Null => None, v @ Value::Object(_) => Some(v.clone()), o => Some(json!({ "title": o })) },
        "refine" => r.get("result").filter(|v| !v.is_null()).cloned(),
        _ => None,
    }
}

pub fn validate_output(kind: &str, output: &Value) -> Vec<String> {
    let Some(obj) = output.as_object() else { return vec![format!("the {kind} answer is not a JSON object")] };
    let mut problems = Vec::new();
    match kind {
        "title" => match obj.get("title").and_then(Value::as_str) {
            Some(t) if !t.trim().is_empty() => {}
            Some(_) => problems.push("title is empty".to_owned()),
            None => problems.push("title is missing or not a string".to_owned()),
        },
        "refine" => refine_problems(obj, &mut problems),
        other => problems.push(format!("no schema for kind {other:?}")),
    }
    problems
}

fn refine_problems(obj: &Map<String, Value>, problems: &mut Vec<String>) {
    let (ak, rev) = (obj.get("kind").and_then(Value::as_str).unwrap_or(""), obj.get("revision").and_then(Value::as_str).unwrap_or(""));
    let qs = match obj.get("questions") { None | Some(Value::Null) => &[][..], Some(Value::Array(items)) => items.as_slice(), Some(_) => { problems.push("questions is not a list".to_owned()); &[][..] } };
    match ak {
        "revision" if rev.trim().is_empty() => problems.push("a revision has no revised text".to_owned()),
        "revision" | "unchanged" => {}
        "questions" => {
            if qs.is_empty() { problems.push("questions came back with no question".to_owned()); }
            if qs.len() > 3 { problems.push(format!("{} questions, more than 3", qs.len())); }
            for (i, q) in qs.iter().enumerate() { if q["question"].as_str().is_none_or(|s| s.trim().is_empty()) { problems.push(format!("question {} has no text", i + 1)); } }
        }
        other => problems.push(format!("refine kind {other:?} is not revision, unchanged or questions")),
    }
    if ak != "questions" && !qs.is_empty() { problems.push(format!("a {ak} answer carries questions")); }
}

pub fn run_regression(fixtures_dir: &Path) -> Result<RegressionReport> {
    let mut files: Vec<String> = fs::read_dir(fixtures_dir).with_context(|| format!("Could not read the fixtures in {}", fixtures_dir.display()))?
        .filter_map(Result::ok).filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().to_str().map(str::to_owned)).filter(|n| is_receipt_name(n)).collect();
    files.sort();
    let mut report = RegressionReport { total: 0, passed: 0, failed: 0, failures: Vec::new() };
    for file in files {
        report.total += 1;
        let checked = (|| -> Result<(String, Option<String>)> {
            let f: Value = serde_json::from_str(&fs::read_to_string(fixtures_dir.join(&file))?).context("not JSON")?;
            let (name, Some(kind), Some(expect)) = (f["name"].as_str().unwrap_or(&file).to_owned(), f["kind"].as_str(), f["expect_valid"].as_bool()) else {
                if f["kind"].as_str().is_none() { bail!("no kind"); }
                bail!("no expect_valid");
            };
            let probs = validate_output(kind, &f["output"]);
            Ok((name, (probs.is_empty() != expect).then(|| if expect { format!("expected valid: {}", probs.join("; ")) } else { "expected invalid, but it validated".to_owned() })))
        })();
        match checked {
            Ok((_, None)) => report.passed += 1,
            Ok((name, Some(reason))) => { report.failed += 1; report.failures.push(RegressionFailure { file, name, reason }); }
            Err(err) => { report.failed += 1; report.failures.push(RegressionFailure { name: file.clone(), file, reason: format!("{err:#}") }); }
        }
    }
    Ok(report)
}

// ---- F106: prompt outcome report + deleted-task tombstones

pub const TOMBSTONES_FILE: &str = "report-outcomes.jsonl";
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeTombstone { pub id: u32, pub source: String, pub outcome: String, pub checks: String, pub reviewed: bool, pub at: i64 }
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportTask { pub id: u32, pub source: String, pub state: String, pub checks: String, pub discarded: bool, pub follow_ups: u32 }

pub fn append_tombstone(state_dir: &Path, t: &OutcomeTombstone) -> Result<()> {
    fs::create_dir_all(state_dir).with_context(|| format!("Could not make {}", state_dir.display()))?;
    let path = state_dir.join(TOMBSTONES_FILE);
    OpenOptions::new().create(true).append(true).open(&path).with_context(|| format!("Could not open {}", path.display()))?
        .write_all(format!("{}\n", serde_json::to_string(t)?).as_bytes()).with_context(|| format!("Could not write {}", path.display()))
}

pub fn load_tombstones(state_dir: &Path) -> Result<Vec<OutcomeTombstone>> {
    let path = state_dir.join(TOMBSTONES_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("Could not read {}", path.display())),
    };
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() { continue; }
        match serde_json::from_str::<OutcomeTombstone>(trimmed) {
            Ok(stone) => out.push(stone),
            Err(err) => eprintln!("entomatica: skipping corrupt tombstone in {} line {}: {err}", path.display(), i + 1),
        }
    }
    Ok(out)
}

#[derive(Default, Clone, Copy, Serialize)]
struct Tally { total: u32, passed: u32, failed: u32, unverified: u32, queued_or_active: u32, reviewed: u32, deleted: u32, follow_ups: u32 }

impl Tally {
    fn add(&mut self, o: &Tally) {
        self.total += o.total; self.passed += o.passed; self.failed += o.failed; self.unverified += o.unverified;
        self.queued_or_active += o.queued_or_active; self.reviewed += o.reviewed; self.deleted += o.deleted; self.follow_ups += o.follow_ups;
    }
    fn verdict(&mut self, reviewed: bool, checks: &str) {
        match checks.trim().to_ascii_lowercase().as_str() {
            "passed" | "pass" | "ok" | "success" | "green" => self.passed += 1,
            _ if reviewed => self.passed += 1,
            "failed" | "fail" | "error" | "red" => self.failed += 1,
            _ => self.unverified += 1,
        }
    }
}

pub fn enhanced_report(tasks: &[ReportTask], tombstones: &[OutcomeTombstone], reviewed_ids: &[u32]) -> Value {
    let (task_ids, rev_set): (HashSet<u32>, HashSet<u32>) = (tasks.iter().map(|t| t.id).collect(), reviewed_ids.iter().copied().collect());
    let key = |s: &str| { let s = s.trim(); if s.is_empty() { "unknown".to_owned() } else { s.to_owned() } };
    let mut sources: BTreeMap<String, Tally> = BTreeMap::new();
    for t in tasks {
        let row = sources.entry(key(&t.source)).or_default();
        let rev = rev_set.contains(&t.id);
        (row.total, row.follow_ups, row.reviewed) = (row.total + 1, row.follow_ups + t.follow_ups, row.reviewed + u32::from(rev));
        if t.state != "done" { row.queued_or_active += 1; } else if t.discarded { row.failed += 1; } else { row.verdict(rev, &t.checks); }
    }
    let mut latest: BTreeMap<u32, &OutcomeTombstone> = BTreeMap::new();
    for t in tombstones { if !task_ids.contains(&t.id) && !latest.get(&t.id).is_some_and(|s| s.at > t.at) { latest.insert(t.id, t); } }
    for t in latest.values() {
        let row = sources.entry(key(&t.source)).or_default();
        let rev = t.reviewed || rev_set.contains(&t.id);
        (row.total, row.deleted, row.reviewed) = (row.total + 1, row.deleted + 1, row.reviewed + u32::from(rev));
        match t.outcome.trim().to_ascii_lowercase().as_str() {
            "passed" => row.passed += 1,
            "failed" | "discarded" => row.failed += 1,
            _ => row.verdict(rev, &t.checks),
        }
    }
    let mut totals = Tally::default();
    for row in sources.values() { totals.add(row); }
    json!({ "sources": sources, "totals": totals })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_that_came_too_late_is_a_whole_call() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(RECEIPTS_SUBDIR);
        fs::create_dir_all(&folder).unwrap();
        let receipt = json!({ "kind": "title", "outcome": "kept", "sent": "Name it", "title": "Fix the shed" });
        fs::write(folder.join("one.json"), receipt.to_string()).unwrap();
        let replayed = replay_receipt(dir.path(), "one.json").unwrap();
        assert!(replayed.valid, "{:?}", replayed.problems);
    }
}
