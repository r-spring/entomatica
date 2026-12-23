//! Small observed summaries a board shows beside a task, and the offline checks on helper calls:
//!
//! - F172: an activity strip of event buckets, a context-window cue, and a parent's child lanes.
//! - F12: the newest partial reply, read from the tail of a session's transcript.
//! - F83: listing, reading and replaying helper receipts offline, and a fixture regression run.
//! - F106: the prompt outcome report with review verdicts and tombstones for deleted tasks.
//!
//! Nothing here starts a process, opens a connection or asks a model. Transcripts and receipts
//! are only read; the one file written is the board's own `report-outcomes.jsonl`.
//!
//! Adapted from `src/activity-summary.ts`,
//! `src/helper-receipt.ts` and `src/efficiency.ts`
//! (r-spring/entomatical `development/entomatica` at revision
//! 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU General Public License version 3). Changed:
//! rewritten in Rust with fixed-size buckets anchored on the newest event instead of time
//! slices with dominant categories; the context cue uses fixed 65%/85% bands with a token
//! fallback when no limit is known; receipts are replayed against the title and refine answer
//! shapes of `src/helper.rs` and `src/refine.rs`; the outcome report counts review verdicts and
//! deleted tasks from an append-only tombstone file.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

// ---------------------------------------------------------------------------------------------
// F172: activity strip, context summary, child lanes

/// One observed event: when it happened (seconds) and whether it was an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventPoint {
    pub at: i64,
    pub error: bool,
}

/// One bucket of the strip: `[start, end)`, its events and errors, and its intensity 0..=4
/// relative to the busiest bucket shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityBucket {
    pub start: i64,
    pub end: i64,
    pub count: u32,
    pub errors: u32,
    pub intensity: u8,
}

/// Buckets of `bucket_secs` seconds from the first event's bucket to the newest event's bucket,
/// keeping only the newest `max_buckets`. Empty when there are no events, the width is not
/// positive or no bucket may be shown. The order of `events` does not matter.
pub fn activity_strip(events: &[EventPoint], bucket_secs: i64, max_buckets: usize) -> Vec<ActivityBucket> {
    if events.is_empty() || bucket_secs <= 0 || max_buckets == 0 {
        return Vec::new();
    }
    let slot = |at: i64| at.div_euclid(bucket_secs);
    let first = events.iter().map(|e| slot(e.at)).min().unwrap_or(0);
    let last = events.iter().map(|e| slot(e.at)).max().unwrap_or(0);
    let span = last.saturating_sub(first).saturating_add(1);
    let shown = usize::try_from(span).unwrap_or(usize::MAX).min(max_buckets);
    let from = last - (shown as i64 - 1);
    let mut buckets: Vec<ActivityBucket> = (0..shown)
        .map(|i| {
            let start = (from + i as i64).saturating_mul(bucket_secs);
            ActivityBucket { start, end: start.saturating_add(bucket_secs), count: 0, errors: 0, intensity: 0 }
        })
        .collect();
    for event in events {
        let at = slot(event.at);
        if at < from {
            continue;
        }
        let bucket = &mut buckets[(at - from) as usize];
        bucket.count = bucket.count.saturating_add(1);
        if event.error {
            bucket.errors = bucket.errors.saturating_add(1);
        }
    }
    let peak = buckets.iter().map(|b| b.count).max().unwrap_or(0);
    if peak > 0 {
        for bucket in &mut buckets {
            if bucket.count > 0 {
                // Ceiling of count * 4 / peak, so any activity shows as at least 1.
                let scaled = (u64::from(bucket.count) * 4).div_ceil(u64::from(peak));
                bucket.intensity = scaled.clamp(1, 4) as u8;
            }
        }
    }
    buckets
}

/// Tokens used when no limit is known: at or past this the cue is `warm`.
pub const FALLBACK_WARM_TOKENS: u64 = crate::transcripts::CONTEXT_WARM_TOKENS;
/// Tokens used when no limit is known: at or past this the cue is `hot`.
pub const FALLBACK_HOT_TOKENS: u64 = crate::transcripts::CONTEXT_HOT_TOKENS;

/// How full a session's context window is. `percent` is shown only when the limit is known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSummary {
    pub used_tokens: u64,
    pub limit_tokens: Option<u64>,
    pub percent: Option<u8>,
    pub cue: String,
}

/// Delegates to `crate::transcripts::ContextBudgetCue::evaluate` so context-budget boundaries
/// have a single definition (rounded percentage with 65%/85% bands; 100k/160k token fallback).
pub fn context_summary(used: u64, limit: Option<u64>) -> ContextSummary {
    let limit = limit.filter(|&l| l > 0);
    let (percent, cue) = crate::transcripts::ContextBudgetCue::evaluate(used, limit);
    let cue = match cue {
        crate::transcripts::ContextBudgetCue::Normal => "normal",
        crate::transcripts::ContextBudgetCue::Warm => "warm",
        crate::transcripts::ContextBudgetCue::Hot => "hot",
    };
    ContextSummary { used_tokens: used, limit_tokens: limit, percent, cue: cue.to_owned() }
}

/// A task as the board knows it, borrowed for building lanes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildTask<'a> {
    pub id: u32,
    pub parent: Option<u32>,
    pub title: &'a str,
    pub state: &'a str,
    pub group: &'a str,
    pub line: &'a str,
}

/// One lane under a parent: a direct child task, as shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildLane {
    pub id: u32,
    pub title: String,
    pub state: String,
    pub group: String,
    pub line: String,
}

/// The direct children of `parent_id`, by id. A task is never its own lane.
pub fn child_lanes(tasks: &[ChildTask<'_>], parent_id: u32) -> Vec<ChildLane> {
    let mut lanes: Vec<ChildLane> = tasks
        .iter()
        .filter(|t| t.parent == Some(parent_id) && t.id != parent_id)
        .map(|t| ChildLane {
            id: t.id,
            title: t.title.to_owned(),
            state: t.state.to_owned(),
            group: t.group.to_owned(),
            line: t.line.to_owned(),
        })
        .collect();
    lanes.sort_by_key(|l| l.id);
    lanes.dedup_by_key(|l| l.id);
    lanes
}

// ---------------------------------------------------------------------------------------------
// F12: partial streaming reply

/// The most of a transcript's end that is read for a partial reply.
pub const PARTIAL_TAIL_BYTES: u64 = 256 * 1024;

/// The newest assistant text in a JSONL transcript, read from at most its last 256 KiB and never
/// written. Consecutive trailing deltas are joined in order. Claude (`message.content[].text`),
/// Codex (`payload.content[].output_text`, `agent_message`, `delta`) and plain `text` records are
/// read; malformed lines are skipped. The text is trimmed and, when longer than `max_chars`
/// characters, its newest part is kept behind a leading `…` so the whole is `max_chars`
/// characters. `None` when the file is missing or unreadable, or nothing is found.
pub fn partial_reply(transcript_path: &Path, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return None;
    }
    let mut file = fs::File::open(transcript_path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(PARTIAL_TAIL_BYTES);
    let (seek_to, check_prev_byte) = if start > 0 { (start - 1, true) } else { (0, false) };
    file.seek(SeekFrom::Start(seek_to)).ok()?;
    let to_read = len.saturating_sub(seek_to);
    let mut bytes = Vec::with_capacity(to_read as usize);
    file.take(to_read).read_to_end(&mut bytes).ok()?;
    let (starts_on_boundary, slice) = if check_prev_byte {
        let (&prev, rest) = bytes.split_first()?;
        (prev == b'\n', rest)
    } else {
        (true, bytes.as_slice())
    };
    let text = String::from_utf8_lossy(slice);
    let mut lines: Vec<&str> = text.lines().collect();
    // A read that starts mid-line drops its first partial slice; a boundary at '\n' keeps it.
    if !starts_on_boundary && !lines.is_empty() {
        lines.remove(0);
    }
    let mut deltas: Vec<String> = Vec::new();
    for line in lines.iter().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else { continue };
        match assistant_text(&record) {
            Some(Found::Delta(piece)) => deltas.push(piece),
            Some(Found::Whole(whole)) => {
                if deltas.is_empty() {
                    if !whole.trim().is_empty() {
                        return clip(&whole, max_chars);
                    }
                } else {
                    break;
                }
            }
            None => {}
        }
    }
    if deltas.is_empty() {
        return None;
    }
    deltas.reverse();
    clip(&deltas.concat(), max_chars)
}

enum Found {
    Whole(String),
    Delta(String),
}

fn joined_texts(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => {
            let parts: Vec<&str> = items
                .iter()
                .filter(|item| {
                    let kind = item["type"].as_str().unwrap_or("text");
                    matches!(kind, "text" | "output_text")
                })
                .filter_map(|item| item["text"].as_str())
                .collect();
            (!parts.is_empty()).then(|| parts.join(""))
        }
        _ => None,
    }
}

fn assistant_text(record: &Value) -> Option<Found> {
    let kind = record["type"].as_str().unwrap_or("");
    // Claude: {"type":"assistant","message":{"role":"assistant","content":[...]}}
    if record["message"].is_object() && (kind == "assistant" || record["message"]["role"] == "assistant") {
        return joined_texts(&record["message"]["content"]).map(Found::Whole);
    }
    // Codex rollouts wrap records in a payload.
    let payload = &record["payload"];
    if payload.is_object() {
        let pkind = payload["type"].as_str().unwrap_or("");
        if pkind == "message" && payload["role"] == "assistant" {
            return joined_texts(&payload["content"]).map(Found::Whole);
        }
        if pkind == "agent_message" {
            return payload["message"].as_str().map(|s| Found::Whole(s.to_owned()));
        }
        if pkind.ends_with("delta") {
            return payload["delta"].as_str().map(|s| Found::Delta(s.to_owned()));
        }
        return None;
    }
    let role = record["role"].as_str().unwrap_or("");
    let is_non_assistant_role = matches!(role, "user" | "system" | "tool");
    let assistant = role == "assistant"
        || (!is_non_assistant_role
            && (kind.contains("assistant")
                || kind == "agent_message"
                || (kind.contains("message") && !kind.contains("user") && !kind.contains("system"))));
    if !assistant {
        return None;
    }
    if let Some(delta) = record["delta"].as_str() {
        return Some(Found::Delta(delta.to_owned()));
    }
    if let Some(delta) = record["delta"]["text"].as_str() {
        return Some(Found::Delta(delta.to_owned()));
    }
    if let Some(text) = joined_texts(&record["content"]) {
        return Some(Found::Whole(text));
    }
    record["text"]
        .as_str()
        .or_else(|| record["output_text"].as_str())
        .or_else(|| record["message"].as_str())
        .map(|s| Found::Whole(s.to_owned()))
}

fn clip(text: &str, max_chars: usize) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let count = text.chars().count();
    if count <= max_chars {
        return Some(text.to_owned());
    }
    let keep = max_chars - 1;
    let tail: String = text.chars().skip(count - keep).collect();
    Some(format!("…{}", tail.trim_start()))
}

// ---------------------------------------------------------------------------------------------
// F83: helper receipts, offline replay, fixture regression

/// The folder under a board's state folder that holds helper receipts.
pub const RECEIPTS_SUBDIR: &str = "helpers";

/// One receipt as listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptSummary {
    pub name: String,
    pub kind: String,
    pub outcome: String,
    pub provider: String,
    pub model: String,
    pub started: i64,
    pub bytes: u64,
}

/// What an offline replay found. `valid` is true when `problems` is empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayResult {
    pub name: String,
    pub kind: String,
    pub outcome: String,
    pub output_checked: bool,
    pub valid: bool,
    pub problems: Vec<String>,
}

/// One fixture that did not come out as expected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegressionFailure {
    pub file: String,
    pub name: String,
    pub reason: String,
}

/// The totals of a fixture run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegressionReport {
    pub total: u32,
    pub passed: u32,
    pub failed: u32,
    pub failures: Vec<RegressionFailure>,
}

fn is_receipt_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains("..")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains('\0')
        && name.len() > ".json".len()
        && name.ends_with(".json")
}

/// The receipts in `<state_dir>/helpers/`, newest first (by their start, then name). Hidden and
/// non-JSON files are left out; a receipt that cannot be parsed is listed with kind `unreadable`.
/// No folder means no receipts.
pub fn list_receipts(state_dir: &Path) -> Result<Vec<ReceiptSummary>> {
    let dir = state_dir.join(RECEIPTS_SUBDIR);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("Could not read {}", dir.display())),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if !is_receipt_name(&name) || !entry.file_type()?.is_file() {
            continue;
        }
        let bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let parsed = fs::read_to_string(entry.path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let text = |v: &Value, key: &str| v[key].as_str().unwrap_or("").to_owned();
        let summary = match parsed {
            Some(v) if v.is_object() => ReceiptSummary {
                kind: text(&v, "kind"),
                outcome: text(&v, "outcome"),
                provider: text(&v, "provider"),
                model: text(&v, "model"),
                started: v["started"].as_i64().unwrap_or(0),
                name,
                bytes,
            },
            _ => ReceiptSummary {
                name,
                kind: "unreadable".to_owned(),
                outcome: String::new(),
                provider: String::new(),
                model: String::new(),
                started: 0,
                bytes,
            },
        };
        found.push(summary);
    }
    found.sort_by(|a, b| b.started.cmp(&a.started).then_with(|| b.name.cmp(&a.name)));
    Ok(found)
}

/// One receipt by its file name. Names that could reach outside `helpers/` are refused, and the
/// resolved file must still be inside it.
pub fn read_receipt(state_dir: &Path, name: &str) -> Result<Value> {
    ensure!(is_receipt_name(name), "Not a receipt name: {name:?}");
    let dir = state_dir.join(RECEIPTS_SUBDIR);
    let file = dir.join(name);
    let real_dir = dir.canonicalize().with_context(|| format!("No receipts folder at {}", dir.display()))?;
    let real = file.canonicalize().with_context(|| format!("No receipt {name}"))?;
    ensure!(real.starts_with(&real_dir) && real.parent() == Some(real_dir.as_path()), "The receipt {name} is outside {}", dir.display());
    ensure!(real.is_file(), "The receipt {name} is not a file");
    let text = fs::read_to_string(&real).with_context(|| format!("Could not read the receipt {name}"))?;
    let value: Value = serde_json::from_str(&text).with_context(|| format!("The receipt {name} is not JSON"))?;
    ensure!(value.is_object(), "The receipt {name} is not a JSON object");
    Ok(value)
}

/// Check a receipt again, offline: its kind, what was sent, its outcome and, for an answered
/// call, that the answer kept has the shape its kind asks for. No model, process or network.
pub fn replay_receipt(state_dir: &Path, name: &str) -> Result<ReplayResult> {
    let receipt = read_receipt(state_dir, name)?;
    let mut problems = Vec::new();
    let kind = receipt["kind"].as_str().unwrap_or("").to_owned();
    if !matches!(kind.as_str(), "title" | "refine") {
        problems.push(format!("kind {kind:?} is neither title nor refine"));
    }
    let sent = receipt["sent"].as_str().or_else(|| receipt["prompt"].as_str()).unwrap_or("");
    if sent.trim().is_empty() {
        problems.push("nothing sent is recorded (no sent or prompt)".to_owned());
    }
    let outcome = receipt["outcome"].as_str().unwrap_or("").to_owned();
    let mut output_checked = false;
    match outcome.as_str() {
        "" => problems.push("no outcome".to_owned()),
        "running" => problems.push("the call never finished: its outcome is still running".to_owned()),
        "answered" | "done" | "ok" => {
            output_checked = true;
            match receipt_output(&kind, &receipt) {
                Some(output) => problems.extend(validate_output(&kind, &output)),
                None => problems.push("an answered call kept no answer".to_owned()),
            }
        }
        // A call that failed, timed out, was cancelled or was unusable keeps its reason.
        _ => {
            if receipt["error"].as_str().is_none_or(|e| e.trim().is_empty()) {
                problems.push(format!("outcome {outcome} gives no error"));
            }
        }
    }
    Ok(ReplayResult { name: name.to_owned(), kind, outcome, output_checked, valid: problems.is_empty(), problems })
}

// The answer a receipt kept: `output` when there is one, else what its helper writes, the title
// (as a string or an object) or the refine `result`.
fn receipt_output(kind: &str, receipt: &Value) -> Option<Value> {
    if let Some(output) = receipt.get("output").filter(|v| !v.is_null()) {
        return Some(output.clone());
    }
    match kind {
        "title" => match receipt.get("title")? {
            Value::Null => None,
            Value::Object(_) => receipt.get("title").cloned(),
            other => Some(json!({ "title": other })),
        },
        "refine" => receipt.get("result").filter(|v| !v.is_null()).cloned(),
        _ => None,
    }
}

/// The problems with an answer of `kind`: `title` wants `{title: non-empty string}`; `refine`
/// wants `{kind: revision|unchanged|questions}`, a non-empty `revision` for a revision, and one to
/// three questions (each with a non-empty `question`) only for questions. Empty means valid.
pub fn validate_output(kind: &str, output: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    let Some(object) = output.as_object() else {
        return vec![format!("the {kind} answer is not a JSON object")];
    };
    match kind {
        "title" => match object.get("title").and_then(Value::as_str) {
            Some(title) if !title.trim().is_empty() => {}
            Some(_) => problems.push("title is empty".to_owned()),
            None => problems.push("title is missing or not a string".to_owned()),
        },
        "refine" => refine_problems(object, &mut problems),
        other => problems.push(format!("no schema for kind {other:?}")),
    }
    problems
}

fn refine_problems(object: &Map<String, Value>, problems: &mut Vec<String>) {
    let answer_kind = object.get("kind").and_then(Value::as_str).unwrap_or("");
    let revision = object.get("revision").and_then(Value::as_str).unwrap_or("");
    let questions = match object.get("questions") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => {
            problems.push("questions is not a list".to_owned());
            Vec::new()
        }
    };
    match answer_kind {
        "revision" => {
            if revision.trim().is_empty() {
                problems.push("a revision has no revised text".to_owned());
            }
        }
        "unchanged" => {}
        "questions" => {
            if questions.is_empty() {
                problems.push("questions came back with no question".to_owned());
            }
            if questions.len() > 3 {
                problems.push(format!("{} questions, more than 3", questions.len()));
            }
            for (i, q) in questions.iter().enumerate() {
                if q["question"].as_str().is_none_or(|s| s.trim().is_empty()) {
                    problems.push(format!("question {} has no text", i + 1));
                }
            }
        }
        other => problems.push(format!("refine kind {other:?} is not revision, unchanged or questions")),
    }
    if answer_kind != "questions" && !questions.is_empty() {
        problems.push(format!("a {answer_kind} answer carries questions"));
    }
}

/// Run every `*.json` fixture in `fixtures_dir` (`{name, kind, output, expect_valid}`), by file
/// name. A fixture passes when its output's validity is what it expects; a fixture that cannot be
/// read counts as failed.
pub fn run_regression(fixtures_dir: &Path) -> Result<RegressionReport> {
    let mut files: Vec<String> = fs::read_dir(fixtures_dir)
        .with_context(|| format!("Could not read the fixtures in {}", fixtures_dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|n| is_receipt_name(n))
        .collect();
    files.sort();
    let mut report = RegressionReport { total: 0, passed: 0, failed: 0, failures: Vec::new() };
    for file in files {
        report.total += 1;
        let checked = (|| -> Result<(String, Option<String>)> {
            let text = fs::read_to_string(fixtures_dir.join(&file))?;
            let fixture: Value = serde_json::from_str(&text).context("not JSON")?;
            let name = fixture["name"].as_str().unwrap_or(&file).to_owned();
            let Some(kind) = fixture["kind"].as_str() else { bail!("no kind") };
            let Some(expect) = fixture["expect_valid"].as_bool() else { bail!("no expect_valid") };
            let problems = validate_output(kind, &fixture["output"]);
            let valid = problems.is_empty();
            let reason = (valid != expect).then(|| {
                if expect {
                    format!("expected valid: {}", problems.join("; "))
                } else {
                    "expected invalid, but it validated".to_owned()
                }
            });
            Ok((name, reason))
        })();
        match checked {
            Ok((_, None)) => report.passed += 1,
            Ok((name, Some(reason))) => {
                report.failed += 1;
                report.failures.push(RegressionFailure { file, name, reason });
            }
            Err(error) => {
                report.failed += 1;
                report.failures.push(RegressionFailure { name: file.clone(), file, reason: format!("{error:#}") });
            }
        }
    }
    Ok(report)
}

// ---------------------------------------------------------------------------------------------
// F106: prompt outcome report with review verdicts and deleted-task tombstones

/// The file in a board's state folder that keeps the outcome of each deleted task.
pub const TOMBSTONES_FILE: &str = "report-outcomes.jsonl";

/// What a deleted task came to, kept so the report still counts it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeTombstone {
    pub id: u32,
    pub source: String,
    pub outcome: String,
    pub checks: String,
    pub reviewed: bool,
    pub at: i64,
}

/// Add one tombstone as one line at the end of `<state_dir>/report-outcomes.jsonl`.
pub fn append_tombstone(state_dir: &Path, t: &OutcomeTombstone) -> Result<()> {
    fs::create_dir_all(state_dir).with_context(|| format!("Could not make {}", state_dir.display()))?;
    let path = state_dir.join(TOMBSTONES_FILE);
    let mut line = serde_json::to_string(t)?;
    line.push('\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("Could not open {}", path.display()))?;
    // One write of the whole line, so appends from two processes do not interleave.
    file.write_all(line.as_bytes()).with_context(|| format!("Could not write {}", path.display()))?;
    Ok(())
}

/// Every tombstone, oldest first. No file means none; blank lines are skipped and a line that is
/// not a tombstone is an error naming its line number.
pub fn load_tombstones(state_dir: &Path) -> Result<Vec<OutcomeTombstone>> {
    let path = state_dir.join(TOMBSTONES_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("Could not read {}", path.display())),
    };
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| serde_json::from_str(l.trim()).with_context(|| format!("{} line {} is not a tombstone", path.display(), i + 1)))
        .collect()
}

/// A task as the report counts it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportTask {
    pub id: u32,
    pub source: String,
    pub state: String,
    pub checks: String,
    pub discarded: bool,
    pub follow_ups: u32,
}

#[derive(Default, Clone, Copy)]
struct Tally {
    total: u32,
    passed: u32,
    failed: u32,
    unverified: u32,
    queued_or_active: u32,
    reviewed: u32,
    deleted: u32,
    follow_ups: u32,
}

impl Tally {
    fn add(&mut self, other: &Tally) {
        self.total += other.total;
        self.passed += other.passed;
        self.failed += other.failed;
        self.unverified += other.unverified;
        self.queued_or_active += other.queued_or_active;
        self.reviewed += other.reviewed;
        self.deleted += other.deleted;
        self.follow_ups += other.follow_ups;
    }

    fn to_json(self) -> Value {
        json!({
            "total": self.total,
            "passed": self.passed,
            "failed": self.failed,
            "unverified": self.unverified,
            "queued_or_active": self.queued_or_active,
            "reviewed": self.reviewed,
            "deleted": self.deleted,
            "follow_ups": self.follow_ups,
        })
    }
}

fn checks_passed(checks: &str) -> bool {
    matches!(checks.trim().to_ascii_lowercase().as_str(), "passed" | "pass" | "ok" | "success" | "green")
}

fn checks_failed(checks: &str) -> bool {
    matches!(checks.trim().to_ascii_lowercase().as_str(), "failed" | "fail" | "error" | "red")
}

fn source_key(source: &str) -> String {
    let s = source.trim();
    if s.is_empty() { "unknown".to_owned() } else { s.to_owned() }
}

/// Per-source tallies of tasks and deleted tasks, and their totals:
/// `{"sources": {source: {total, passed, failed, unverified, queued_or_active, reviewed, deleted,
/// follow_ups}}, "totals": {...}}`. A task not done is queued or active. A done task that was
/// discarded failed; one in `reviewed_ids` (approved on review) or whose checks passed passed;
/// one whose checks failed failed; any other is unverified. A tombstone counts as a deleted task
/// of its source by its outcome (`passed`, `failed` or `discarded`, else its checks and review);
/// a tombstone for a task still on the board, or an older one for the same id, is not counted.
pub fn enhanced_report(tasks: &[ReportTask], tombstones: &[OutcomeTombstone], reviewed_ids: &[u32]) -> Value {
    let task_ids: HashSet<u32> = tasks.iter().map(|t| t.id).collect();
    let reviewed_set: HashSet<u32> = reviewed_ids.iter().copied().collect();
    let mut sources: BTreeMap<String, Tally> = BTreeMap::new();
    for task in tasks {
        let tally = sources.entry(source_key(&task.source)).or_default();
        tally.total += 1;
        tally.follow_ups += task.follow_ups;
        let reviewed = reviewed_set.contains(&task.id);
        if reviewed {
            tally.reviewed += 1;
        }
        if task.state != "done" {
            tally.queued_or_active += 1;
        } else if task.discarded {
            tally.failed += 1;
        } else if reviewed || checks_passed(&task.checks) {
            tally.passed += 1;
        } else if checks_failed(&task.checks) {
            tally.failed += 1;
        } else {
            tally.unverified += 1;
        }
    }
    // The newest tombstone of each deleted id that is no longer on the board.
    let mut latest: BTreeMap<u32, &OutcomeTombstone> = BTreeMap::new();
    for t in tombstones {
        if task_ids.contains(&t.id) {
            continue;
        }
        match latest.get(&t.id) {
            Some(seen) if seen.at > t.at => {}
            _ => {
                latest.insert(t.id, t);
            }
        }
    }
    for t in latest.values() {
        let tally = sources.entry(source_key(&t.source)).or_default();
        tally.total += 1;
        tally.deleted += 1;
        let reviewed = t.reviewed || reviewed_set.contains(&t.id);
        if reviewed {
            tally.reviewed += 1;
        }
        match t.outcome.trim().to_ascii_lowercase().as_str() {
            "passed" => tally.passed += 1,
            "failed" | "discarded" => tally.failed += 1,
            _ if reviewed || checks_passed(&t.checks) => tally.passed += 1,
            _ if checks_failed(&t.checks) => tally.failed += 1,
            _ => tally.unverified += 1,
        }
    }
    let mut totals = Tally::default();
    let mut by_source = Map::new();
    for (source, tally) in &sources {
        totals.add(tally);
        by_source.insert(source.clone(), tally.to_json());
    }
    json!({ "sources": Value::Object(by_source), "totals": totals.to_json() })
}
