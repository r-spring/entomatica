//! Failure log beside the board (`errors.jsonl`) with secret redaction and atomic compaction.
//! Adapted from `src/error-log.ts` (r-spring/entomatical `development/entomatica` @ 1a7e7f0,
//! GNU GPL version 3).
use crate::{board::Board, util::{fsx, redact, text, time}};
use anyhow::Result;
use serde_json::{json, Value};
use std::{fs::{self, OpenOptions}, io::{ErrorKind, Write}, path::PathBuf};

const LARGEST: u64 = 1 << 20;
const LONGEST: usize = 2000;

fn file(db: &Board) -> PathBuf { db.state_dir().join("errors.jsonl") }

fn write(db: &mut Board, action: &str, task: Option<u32>, stage: &str, message: &str) -> Result<()> {
    let mut line = json!({ "at": time::now_u64(), "action": action, "message": text::clip_chars(&redact::redact_text(message), LONGEST) });
    if !stage.is_empty() { line["stage"] = json!(stage); }
    if let Some(id) = task {
        line["task"] = json!(id);
        if let Ok(t) = db.task(id) {
            for (k, v) in [("title", &t.title), ("provider", &t.provider), ("account", &t.account), ("model", &t.model), ("effort", &t.effort), ("permission", &t.permission), ("ultracode", &t.ultracode)] {
                if !v.is_empty() { line[k] = json!(v); }
            }
        }
    }
    let path = file(db);
    if fs::metadata(&path).is_ok_and(|m| m.len() > LARGEST) {
        let all = fs::read(&path)?;
        let from = all.len() / 2;
        let start = all[from..].iter().position(|&b| b == b'\n').map_or(all.len(), |i| from + i + 1);
        fsx::atomic_write(&path, &all[start..])?;
    }
    writeln!(OpenOptions::new().create(true).append(true).open(&path)?, "{line}")?;
    Ok(())
}

pub fn note(db: &mut Board, action: &str, task: Option<u32>, stage: &str, message: &str) {
    let _ = write(db, action, task, stage, message);
}

/// Newest failures, oldest first, reading only the tail bytes needed.
pub fn read(db: &Board, most: usize) -> Result<Vec<Value>> {
    if most == 0 { return Ok(Vec::new()); }
    let path = file(db);
    let len = match fs::metadata(&path) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut budget = most.saturating_mul(4096).max(64 * 1024);
    let mut all = loop {
        let lines = match fsx::read_tail_lines(&path, budget) {
            Ok(l) => l,
            Err(e) if e.root_cause().downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == ErrorKind::NotFound) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let parsed: Vec<Value> = lines.iter().filter_map(|l| serde_json::from_str(l).ok()).collect();
        if parsed.len() >= most || (budget as u64) >= len { break parsed; }
        budget = budget.saturating_mul(4).min(usize::try_from(len).unwrap_or(usize::MAX));
    };
    let keep = all.len().saturating_sub(most);
    Ok(all.split_off(keep))
}

pub fn clear(db: &Board) -> Result<bool> {
    match fs::remove_file(file(db)) { Ok(()) => Ok(true), Err(e) if e.kind() == ErrorKind::NotFound => Ok(false), Err(e) => Err(e.into()) }
}
