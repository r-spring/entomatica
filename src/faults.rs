//! A record of what went wrong when a task was started, finished, merged, discarded or checked,
//! kept beside the board so that it can be read after the terminal that showed it has closed.
//! What a line holds, the cap on its size and the removal of anything that looks like a key
//! follow `src/error-log.ts` (r-spring/entomatical `development/entomatica`
//! at 1a7e7f0, GNU GPL version 3, by its LICENSE file).
//! Changed: rewritten in Rust as one JSONL file (`errors.jsonl`) with its older half dropped when full.
use crate::board::Board;
use anyhow::Result;
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const LARGEST: u64 = 1 << 20;
const LONGEST: usize = 2000;

fn file(db: &Board) -> PathBuf {
    db.state_dir().join("errors.jsonl")
}

// A word that looks like a key or a token is not kept, nor is the word after "Bearer".
fn plain(text: &str) -> String {
    const STARTS: [&str; 10] = [
        "sk-", "ghp_", "gho_", "ghs_", "ghu_", "github_pat_", "xoxb-", "xoxp-", "eyJ", "AKIA",
    ];
    let secretive = |word: &str| {
        let word = word.trim_matches(|c: char| !(c.is_ascii_alphanumeric() || "_-.".contains(c)));
        word.len() >= 20 && STARTS.iter().any(|start| word.starts_with(start))
    };
    let mut out = String::with_capacity(text.len());
    let mut after_bearer = false;
    for piece in text.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end();
        if !word.is_empty() && (after_bearer || secretive(word)) {
            out.push_str("[removed]");
            out.push_str(&piece[word.len()..]);
        } else {
            out.push_str(piece);
        }
        if !word.is_empty() {
            after_bearer = word.to_ascii_lowercase().ends_with("bearer");
        }
    }
    out
}

fn write(db: &mut Board, action: &str, task: Option<u32>, stage: &str, message: &str) -> Result<()> {
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let message: String = plain(message).chars().take(LONGEST).collect();
    let mut line = json!({ "at": at, "action": action, "message": message });
    if !stage.is_empty() {
        line["stage"] = json!(stage);
    }
    if let Some(id) = task {
        line["task"] = json!(id);
        if let Ok(t) = db.task(id) {
            for (key, value) in [
                ("title", &t.title),
                ("provider", &t.provider),
                ("account", &t.account),
                ("model", &t.model),
                ("effort", &t.effort),
                ("permission", &t.permission),
                ("ultracode", &t.ultracode),
            ] {
                if !value.is_empty() {
                    line[key] = json!(value);
                }
            }
        }
    }
    let path = file(db);
    if fs::metadata(&path).is_ok_and(|found| found.len() > LARGEST) {
        // Full: the older half goes, from the start of a line.
        let all = fs::read(&path)?;
        let from = all.len() / 2;
        let start = all[from..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(all.len(), |at| from + at + 1);
        fs::write(&path, &all[start..])?;
    }
    let mut out = fs::OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(out, "{line}")?;
    Ok(())
}

/// Keep one line about a failure. This never fails the command that is reporting it.
pub fn note(db: &mut Board, action: &str, task: Option<u32>, stage: &str, message: &str) {
    let _ = write(db, action, task, stage, message);
}

/// The newest failures, oldest first.
pub fn read(db: &Board, most: usize) -> Result<Vec<Value>> {
    let text = match fs::read_to_string(file(db)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let all: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    Ok(all[all.len().saturating_sub(most)..].to_vec())
}

/// Returns whether there was a record to remove.
pub fn clear(db: &Board) -> Result<bool> {
    match fs::remove_file(file(db)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}
