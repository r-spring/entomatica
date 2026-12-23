//! What the board remembers of finished work: a short record of a done task that another task's
//! prompt can point to, and how tasks ended, grouped by where their prompts came from.
//!
//! Adapted from the `reference` verb and `cardRow` of `tools/board.js`,
//! `outcomeOf` of `src/efficiency.ts` and the report of `tools/prompt-outcomes.js`, in
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE
//! file). What is kept: what a record holds and how long each part may be, that a record is named
//! with a stamp and refused once it has changed, the rule for an outcome, and the report's
//! columns. What differs: a record is built from the board when it is asked for, where the
//! original kept an index file; the stamp is a 64-bit FNV-1a sum, not SHA-256, since it tells a
//! stale reference from a current one and does not guard against anyone; and a prompt's source
//! is who added the task, since nothing here drafts a prompt for the user.
use crate::board::{Board, Task};
use crate::handoff;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

const NOTE: &str = "The board's own record only. The prompt and the last reply may be cut short, and the files may be incomplete.";
const TITLE: usize = 200;
const PROMPT: usize = 4000;
const LAST: usize = 1500;
const FILES: usize = 80;

fn clip(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        text.to_owned()
    } else {
        format!("{}…", text.chars().take(most).collect::<String>())
    }
}

// How a done task's work ended: brought into the project, thrown away, or neither.
fn ending(db: &Board, id: u32) -> Result<(&'static str, Option<String>)> {
    let landed = [db.newest(id, "finish")?, db.newest(id, "merge")?]
        .into_iter()
        .flatten()
        // A Finish that stopped part-way is recorded too, and is not a landing.
        .filter(|event| event.data.contains(" into "))
        .max_by_key(|event| event.id);
    if let Some(event) = landed {
        let commit = event
            .data
            .split(" at ")
            .nth(1)
            .map(|rest| rest.chars().take_while(char::is_ascii_hexdigit).collect::<String>())
            .filter(|commit| !commit.is_empty());
        return Ok(("merged", commit));
    }
    Ok(match db.newest(id, "discard")? {
        Some(_) => ("discarded", None),
        None => ("done", None),
    })
}

/// The record of a done task: what it was asked, how it ended and what it left.
fn record(db: &mut Board, id: u32) -> Result<Value> {
    let task = db.task(id)?;
    ensure!(
        task.state == "done",
        "Task #{id} is {}. Only a task that is done can be pointed to",
        task.state
    );
    let more = db.detail(id, true)?;
    let (outcome, commit) = ending(db, id)?;
    let done = db
        .newest(id, "state")?
        .filter(|event| event.data == "done")
        .map(|event| event.at);
    let last = more["turns"]
        .as_array()
        .and_then(|turns| turns.iter().rev().find_map(|t| t["reply"].as_str().filter(|r| !r.trim().is_empty())))
        .unwrap_or_default();
    let files: Vec<&str> = more["activity"]["files"]
        .as_array()
        .map(|files| files.iter().filter_map(Value::as_str).take(FILES).collect())
        .unwrap_or_default();
    let asked: Vec<String> = handoff::follow_ups(db, id, &task.prompt)?
        .iter()
        .rev()
        .take(3)
        .rev()
        .map(|text| clip(&handoff::redact(text.trim()), 300))
        .collect();
    let mut row = Map::new();
    row.insert("id".into(), json!(id));
    row.insert("title".into(), json!(clip(&task.title, TITLE)));
    row.insert("prompt".into(), json!(clip(&handoff::redact(task.prompt.trim()), PROMPT)));
    row.insert("outcome".into(), json!(outcome));
    row.insert("done".into(), json!(done));
    row.insert("provider".into(), json!(task.provider));
    if let Some(commit) = commit {
        row.insert("commit".into(), json!(commit));
    }
    if !task.checks.is_empty() {
        row.insert("checks".into(), json!(task.checks));
    }
    row.insert("files".into(), json!(files));
    if !asked.is_empty() {
        row.insert("asked_later".into(), json!(asked));
    }
    if !last.trim().is_empty() {
        row.insert("last".into(), json!(clip(&handoff::redact(last.trim()), LAST)));
    }
    Ok(Value::Object(row))
}

// Sixteen characters that change when the record does.
fn stamp(record: &Value) -> String {
    let mut sum: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in record.to_string().bytes() {
        sum ^= u64::from(byte);
        sum = sum.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{sum:016x}")
}

/// A done task's record. Asked without a stamp, it comes with the command that names this
/// version of it, for a prompt to carry. Asked with one, it comes only if it is still that
/// version.
pub fn reference(db: &mut Board, id: u32, given: Option<&str>) -> Result<Value> {
    let found = record(db, id);
    let row = match given {
        None => found?,
        Some(given) => {
            ensure!(
                given.len() == 16 && given.bytes().all(|b| b.is_ascii_hexdigit()),
                "Use the exact reference command the board gave"
            );
            found
                .ok()
                .filter(|row| stamp(row) == given.to_ascii_lowercase())
                .with_context(|| format!("Task #{id} is missing or has changed on this board. Pick it again"))?
        }
    };
    let mark = stamp(&row);
    let mut out = Map::new();
    out.insert("source".into(), json!(NOTE));
    if let Value::Object(row) = row {
        out.extend(row);
    }
    out.insert("stamp".into(), json!(mark));
    out.insert("command".into(), json!(format!("entomatica reference {id} {mark}")));
    Ok(Value::Object(out))
}

// Where a task's prompt came from.
fn source(task: &Task, recorded: Option<&String>) -> &'static str {
    if task.prompt.trim_start().starts_with("<!-- handoff:") {
        return "a handoff doc";
    }
    match recorded.map(String::as_str) {
        Some("user") => "typed by the user",
        Some(_) => "added by a session",
        None => "not recorded",
    }
}

/// How a task ended, by the board's own signs: nothing until it is done; failed when its work
/// was thrown away or its checks failed; passed when its checks passed; unverified otherwise.
fn outcome(db: &Board, task: &Task) -> Result<&'static str> {
    if task.state != "done" {
        return Ok("");
    }
    Ok(match (ending(db, task.id)?.0, task.checks.as_str()) {
        ("discarded", _) | (_, "failed") => "failed",
        (_, "passed") => "passed",
        _ => "unverified",
    })
}

/// Every task with how it ended, and the same counted by where the prompts came from.
pub fn report(db: &mut Board) -> Result<Value> {
    let tasks = db.snapshot()?.tasks;
    let recorded: BTreeMap<u32, String> = db.facts("source")?.into_iter().collect();
    let mut rows = Vec::new();
    let mut groups: BTreeMap<&str, Value> = BTreeMap::new();
    for task in &tasks {
        let from = source(task, recorded.get(&task.id));
        let ended = outcome(db, task)?;
        let later = handoff::follow_ups(db, task.id, &task.prompt)?.len();
        let checks = match (task.checks.as_str(), task.has_checks) {
            ("", true) => "not run",
            ("", false) => "none",
            (state, _) => state,
        };
        let group = groups.entry(from).or_insert_with(|| {
            json!({ "source": from, "tasks": 0, "states": {}, "checks": {}, "follow_ups": 0, "passed": 0, "failed": 0, "unverified": 0 })
        });
        let mut count = |path: &[&str], by: u64| {
            let mut at = &mut *group;
            for key in path {
                at = &mut at[*key];
            }
            *at = json!(at.as_u64().unwrap_or(0) + by);
        };
        count(&["tasks"], 1);
        count(&["states", &task.state], 1);
        count(&["checks", checks], 1);
        count(&["follow_ups"], later as u64);
        if !ended.is_empty() {
            count(&[ended], 1);
        }
        rows.push(json!({
            "id": task.id, "title": task.title, "source": from, "state": task.state,
            "checks": checks, "follow_ups": later, "outcome": ended,
        }));
    }
    Ok(json!({ "groups": groups.into_values().collect::<Vec<_>>(), "tasks": rows }))
}

/// The report as a table.
pub fn table(report: &Value) -> String {
    let mut out = vec![
        "Signs only: a task's state, its last run of checks and how its work ended. The groups say how a prompt came about, not how good it was.".to_owned(),
        "| prompt source | tasks | states | checks | follow-ups | passed | failed | unverified |".to_owned(),
        "|---|---|---|---|---|---|---|---|".to_owned(),
    ];
    let counts = |of: &Value| {
        of.as_object()
            .map(|all| all.iter().map(|(key, n)| format!("{key} {n}")).collect::<Vec<_>>().join(", "))
            .unwrap_or_default()
    };
    let groups = report["groups"].as_array().cloned().unwrap_or_default();
    for group in &groups {
        out.push(format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} |",
            group["source"].as_str().unwrap_or_default(),
            group["tasks"],
            counts(&group["states"]),
            counts(&group["checks"]),
            group["follow_ups"],
            group["passed"],
            group["failed"],
            group["unverified"]
        ));
    }
    if groups.is_empty() {
        out.push("| (no task on this board) | 0 | | | 0 | 0 | 0 | 0 |".to_owned());
    }
    out.join("\n")
}
