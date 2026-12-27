//! Finished-work records (`reference`) and prompt-source outcome reports (`report`/`table`).
//! Adapted from `reference`/`cardRow` (`tools/board.js`), `outcomeOf` (`src/efficiency.ts`), and
//! `tools/prompt-outcomes.js`, r-spring/entomatical `development/entomatica` @ 1a7e7f0 (GNU GPL
//! version 3). Built on demand with a 64-bit FNV-1a stamp.
use crate::{activity, board::{Board, Task}, handoff, review, util::{hash::fnv1a_hex, text::truncate_chars}};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};

const NOTE: &str = "The board's own record only. The prompt and the last reply may be cut short, and the files may be incomplete.";
const TITLE: usize = 200;
const PROMPT: usize = 4000;
const LAST: usize = 1500;
const FILES: usize = 80;

fn clip(s: &str, most: usize) -> String { truncate_chars(s, most, "…") }
fn stamp(record: &Value) -> String { fnv1a_hex(record.to_string().as_bytes()) }

/// Whether a finish or merge event says that the work landed: "BRANCH into BRANCH at COMMIT". One that
/// says where a Finish stopped can have the same word in it.
pub(crate) fn landed(data: &str) -> bool { data.contains(" into ") && !data.starts_with("stopped while ") }

fn ending(db: &Board, id: u32) -> Result<(&'static str, Option<String>)> {
    if let Some(ev) = [db.newest(id, "finish")?, db.newest(id, "merge")?].into_iter().flatten()
        .filter(|e| landed(&e.data)).max_by_key(|e| e.id)
    {
        let commit = ev.data.rsplit_once(" at ").map(|(_, r)| r)
            .map(|r| r.chars().take_while(char::is_ascii_hexdigit).collect::<String>()).filter(|c| !c.is_empty());
        return Ok(("merged", commit));
    }
    Ok(if db.newest(id, "discard")?.is_some() { ("discarded", None) } else { ("done", None) })
}

fn record(db: &mut Board, id: u32) -> Result<Value> {
    let task = db.task_readonly(id)?;
    ensure!(task.state == "done", "Task #{id} is {}. Only a task that is done can be pointed to", task.state);
    let (more, (outcome, commit)) = (db.detail(id, true)?, ending(db, id)?);
    let done = db.newest(id, "state")?.filter(|e| e.data == "done").map(|e| e.at);
    let turns = more["turns"].as_array().map_or(&[][..], Vec::as_slice);
    let last = turns.iter().rev().find_map(|t| t["reply"].as_str().filter(|r| !r.trim().is_empty())).unwrap_or_default();
    let files: Vec<&str> = more["activity"]["files"].as_array().map(|fs| fs.iter().filter_map(Value::as_str).take(FILES).collect()).unwrap_or_default();
    let follow: Vec<&str> = turns.iter().filter_map(|t| t["prompt"].as_str()).filter(|p| handoff::is_follow_up(&task.prompt, p)).collect();
    let asked: Vec<String> = follow.iter().rev().take(3).rev().map(|t| clip(&handoff::redact(t.trim()), 300)).collect();
    let mut row = Map::from_iter([
        ("id".into(), json!(id)), ("title".into(), json!(clip(&task.title, TITLE))),
        ("prompt".into(), json!(clip(&handoff::redact(task.prompt.trim()), PROMPT))),
        ("outcome".into(), json!(outcome)), ("done".into(), json!(done)), ("provider".into(), json!(task.provider)),
    ]);
    if let Some(c) = commit { row.insert("commit".into(), json!(c)); }
    if !task.checks.is_empty() { row.insert("checks".into(), json!(task.checks)); }
    row.insert("files".into(), json!(files));
    if !asked.is_empty() { row.insert("asked_later".into(), json!(asked)); }
    if !last.trim().is_empty() { row.insert("last".into(), json!(clip(&handoff::redact(last.trim()), LAST))); }
    Ok(Value::Object(row))
}

pub fn reference(db: &mut Board, id: u32, given: Option<&str>) -> Result<Value> {
    let found = record(db, id);
    let row = match given {
        None => found?,
        Some(g) => {
            ensure!(g.len() == 16 && g.bytes().all(|b| b.is_ascii_hexdigit()), "Use the exact reference command the board gave");
            found.ok().filter(|r| stamp(r) == g.to_ascii_lowercase())
                .with_context(|| format!("Task #{id} is missing or has changed on this board. Pick it again"))?
        }
    };
    let mark = stamp(&row);
    let mut out = Map::from_iter([("source".into(), json!(NOTE))]);
    if let Value::Object(r) = row { out.extend(r); }
    out.insert("stamp".into(), json!(mark));
    out.insert("command".into(), json!(format!("entomatica reference {id} {mark}")));
    Ok(Value::Object(out))
}

fn source(task: &Task, recorded: Option<&String>) -> &'static str {
    if task.prompt.trim_start().starts_with("<!-- handoff:") { return "a handoff doc"; }
    match recorded.map(String::as_str) { Some("user") => "typed by the user", Some(_) => "added by a session", None => "not recorded" }
}

pub fn report(db: &mut Board) -> Result<Value> {
    let tasks = db.snapshot()?.tasks;
    let recorded: BTreeMap<u32, String> = db.facts("source")?.into_iter().collect();
    let reviewed: HashMap<u32, String> = db.facts(review::FACT)?.into_iter().collect();
    // Bulk-load outcomes and turn prompts in two queries instead of N+1 per-task queries.
    let mut merged_ids: HashMap<u32, bool> = HashMap::new();
    let mut discarded_ids: HashMap<u32, bool> = HashMap::new();
    {
        let mut s = db.conn().prepare("SELECT task, kind, data FROM events WHERE kind IN ('finish','merge','discard')")?;
        for row in s.query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
            let (tid, kind, data) = row?;
            if (kind == "finish" || kind == "merge") && landed(&data) {
                merged_ids.insert(tid, true);
            } else if kind == "discard" {
                discarded_ids.insert(tid, true);
            }
        }
    }
    let prompt_by_task: HashMap<u32, &str> = tasks.iter().map(|t| (t.id, t.prompt.as_str())).collect();
    let mut follow_counts: HashMap<u32, usize> = HashMap::new();
    {
        let mut s = db.conn().prepare("SELECT task, prompt FROM turns WHERE prompt <> '' ORDER BY task, id ASC")?;
        for row in s.query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))? {
            let (tid, prompt) = row?;
            if let Some(&orig) = prompt_by_task.get(&tid) {
                if handoff::is_follow_up(orig, &prompt) {
                    *follow_counts.entry(tid).or_insert(0) += 1;
                }
            }
        }
    }
    let (mut rows, mut groups) = (Vec::with_capacity(tasks.len()), BTreeMap::<&str, Value>::new());
    let (mut report_tasks, mut reviewed_ids) = (Vec::with_capacity(tasks.len()), Vec::new());
    for task in &tasks {
        let from = source(task, recorded.get(&task.id));
        let discarded = discarded_ids.contains_key(&task.id);
        let ended = if task.state != "done" { "" } else {
            let outcome = if merged_ids.contains_key(&task.id) { "merged" }
                else if discarded { "discarded" }
                else { "done" };
            match (outcome, task.checks.as_str()) { ("discarded", _) | (_, "failed") => "failed", (_, "passed") => "passed", _ => "unverified" }
        };
        if reviewed.get(&task.id).is_some_and(|s| review::ReviewState::is_marked(s)) { reviewed_ids.push(task.id); }
        report_tasks.push(activity::ReportTask {
            id: task.id,
            source: recorded.get(&task.id).cloned().unwrap_or_else(|| "unknown".to_owned()),
            state: task.state.clone(),
            checks: task.checks.clone(),
            discarded,
            follow_ups: task.attempt.saturating_sub(1),
        });
        let later = follow_counts.get(&task.id).copied().unwrap_or(0);
        let checks = match (task.checks.as_str(), task.has_checks) { ("", true) => "not run", ("", false) => "none", (s, _) => s };
        let group = groups.entry(from).or_insert_with(|| json!({ "source": from, "tasks": 0, "states": {}, "checks": {}, "follow_ups": 0, "passed": 0, "failed": 0, "unverified": 0 }));
        let mut inc = |path: &[&str], by: u64| { let at = path.iter().fold(&mut *group, |v, k| &mut v[*k]); *at = json!(at.as_u64().unwrap_or(0) + by); };
        inc(&["tasks"], 1); inc(&["states", &task.state], 1); inc(&["checks", checks], 1); inc(&["follow_ups"], later as u64);
        if !ended.is_empty() { inc(&[ended], 1); }
        rows.push(json!({ "id": task.id, "title": task.title, "source": from, "state": task.state, "checks": checks, "follow_ups": later, "outcome": ended }));
    }
    let tombstones = activity::load_tombstones(db.state_dir()).unwrap_or_default();
    let enhanced = activity::enhanced_report(&report_tasks, &tombstones, &reviewed_ids);
    Ok(json!({ "groups": groups.into_values().collect::<Vec<_>>(), "tasks": rows, "enhanced": enhanced }))
}

pub fn table(report: &Value) -> String {
    let mut out = vec![
        "Signs only: a task's state, its last run of checks and how its work ended. The groups say how a prompt came about, not how good it was.".into(),
        "| prompt source | tasks | states | checks | follow-ups | passed | failed | unverified |".into(),
        "|---|---|---|---|---|---|---|---|".into(),
    ];
    let counts = |v: &Value| v.as_object().map(|m| m.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ")).unwrap_or_default();
    let groups = report["groups"].as_array().map_or(&[][..], Vec::as_slice);
    for g in groups {
        out.push(format!("| {} | {} | {} | {} | {} | {} | {} | {} |", g["source"].as_str().unwrap_or_default(), g["tasks"], counts(&g["states"]), counts(&g["checks"]), g["follow_ups"], g["passed"], g["failed"], g["unverified"]));
    }
    if groups.is_empty() { out.push("| (no task on this board) | 0 | | | 0 | 0 | 0 | 0 |".into()); }
    out.join("\n")
}
