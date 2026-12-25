//! Finished-work records (`reference`) and prompt-source outcome reports (`report`/`table`).
//! Adapted from `reference`/`cardRow` (`tools/board.js`), `outcomeOf` (`src/efficiency.ts`), and
//! `tools/prompt-outcomes.js`, r-spring/entomatical `development/entomatica` @ 1a7e7f0 (GNU GPL
//! version 3). Built on demand with a 64-bit FNV-1a stamp.
use crate::{board::{Board, Task}, handoff, util::{hash::fnv1a_hex, text::truncate_chars}};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

const NOTE: &str = "The board's own record only. The prompt and the last reply may be cut short, and the files may be incomplete.";
const TITLE: usize = 200;
const PROMPT: usize = 4000;
const LAST: usize = 1500;
const FILES: usize = 80;

fn clip(s: &str, most: usize) -> String { truncate_chars(s, most, "…") }
fn stamp(record: &Value) -> String { fnv1a_hex(record.to_string().as_bytes()) }

fn ending(db: &Board, id: u32) -> Result<(&'static str, Option<String>)> {
    if let Some(ev) = [db.newest(id, "finish")?, db.newest(id, "merge")?].into_iter().flatten()
        .filter(|e| e.data.contains(" into ")).max_by_key(|e| e.id)
    {
        let commit = ev.data.split(" at ").nth(1)
            .map(|r| r.chars().take_while(char::is_ascii_hexdigit).collect::<String>()).filter(|c| !c.is_empty());
        return Ok(("merged", commit));
    }
    Ok(if db.newest(id, "discard")?.is_some() { ("discarded", None) } else { ("done", None) })
}

fn record(db: &mut Board, id: u32) -> Result<Value> {
    let task = db.task(id)?;
    ensure!(task.state == "done", "Task #{id} is {}. Only a task that is done can be pointed to", task.state);
    let (more, (outcome, commit)) = (db.detail(id, true)?, ending(db, id)?);
    let done = db.newest(id, "state")?.filter(|e| e.data == "done").map(|e| e.at);
    let last = more["turns"].as_array().and_then(|ts| ts.iter().rev().find_map(|t| t["reply"].as_str().filter(|r| !r.trim().is_empty()))).unwrap_or_default();
    let files: Vec<&str> = more["activity"]["files"].as_array().map(|fs| fs.iter().filter_map(Value::as_str).take(FILES).collect()).unwrap_or_default();
    let asked: Vec<String> = handoff::follow_ups(db, id, &task.prompt)?.iter().rev().take(3).rev().map(|t| clip(&handoff::redact(t.trim()), 300)).collect();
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
    let (mut rows, mut groups) = (Vec::with_capacity(tasks.len()), BTreeMap::<&str, Value>::new());
    for task in &tasks {
        let from = source(task, recorded.get(&task.id));
        let ended = if task.state != "done" { "" } else {
            match (ending(db, task.id)?.0, task.checks.as_str()) { ("discarded", _) | (_, "failed") => "failed", (_, "passed") => "passed", _ => "unverified" }
        };
        let later = handoff::follow_ups(db, task.id, &task.prompt)?.len();
        let checks = match (task.checks.as_str(), task.has_checks) { ("", true) => "not run", ("", false) => "none", (s, _) => s };
        let group = groups.entry(from).or_insert_with(|| json!({ "source": from, "tasks": 0, "states": {}, "checks": {}, "follow_ups": 0, "passed": 0, "failed": 0, "unverified": 0 }));
        let mut inc = |path: &[&str], by: u64| { let at = path.iter().fold(&mut *group, |v, k| &mut v[*k]); *at = json!(at.as_u64().unwrap_or(0) + by); };
        inc(&["tasks"], 1); inc(&["states", &task.state], 1); inc(&["checks", checks], 1); inc(&["follow_ups"], later as u64);
        if !ended.is_empty() { inc(&[ended], 1); }
        rows.push(json!({ "id": task.id, "title": task.title, "source": from, "state": task.state, "checks": checks, "follow_ups": later, "outcome": ended }));
    }
    Ok(json!({ "groups": groups.into_values().collect::<Vec<_>>(), "tasks": rows }))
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
