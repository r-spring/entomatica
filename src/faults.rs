//! Failure log beside the board (`errors.jsonl`) with secret redaction and atomic compaction.
//! Adapted from `src/error-log.ts` (r-spring/entomatical `development/entomatica` @ 1a7e7f0,
//! GNU GPL version 3).
use crate::{board::Board, util::{fsx, path as upath, redact, text, time}};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::{fs::{self, File, OpenOptions}, io::{ErrorKind, Write}, path::{Path, PathBuf}};

const LARGEST: u64 = 1 << 20;
const LONGEST: usize = 2000;

fn file(db: &Board) -> PathBuf { db.state_dir().join("errors.jsonl") }

fn acquire_lock(state_dir: &Path) -> Result<File> {
    let lock = state_dir.join("errors.lock");
    ensure!(!upath::is_symlink_or_reparse(&lock), "Refusing to use symlinked errors.lock");
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; opts.custom_flags(libc::O_NOFOLLOW); }
    let f = opts.open(&lock)?;
    f.lock()?;
    Ok(f)
}

fn open_append_nofollow(path: &Path) -> Result<File> {
    ensure!(!upath::is_symlink_or_reparse(path), "Refusing to write symlinked errors.jsonl");
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt; opts.custom_flags(libc::O_NOFOLLOW); }
    #[cfg(windows)] { use std::os::windows::fs::OpenOptionsExt; opts.custom_flags(0x0020_0000); }
    let f = opts.open(path)?;
    let meta = f.metadata()?;
    ensure!(meta.is_file(), "errors.jsonl is not a regular file");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(meta.file_attributes() & 0x0400 == 0, "Refusing to write reparse point errors.jsonl");
    }
    Ok(f)
}

fn write(db: &mut Board, action: &str, task: Option<u32>, stage: &str, message: &str) -> Result<()> {
    crate::board::local_dir(db.state_dir())?;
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
    let _lock = acquire_lock(db.state_dir())?;
    let path = file(db);
    ensure!(!upath::is_symlink_or_reparse(&path), "Refusing to write symlinked errors.jsonl");
    if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() > LARGEST) {
        let all = fs::read(&path)?;
        let from = all.len() / 2;
        let start = all[from..].iter().position(|&b| b == b'\n').map_or(all.len(), |i| from + i + 1);
        fsx::atomic_write(&path, &all[start..])?;
    }
    writeln!(open_append_nofollow(&path)?, "{line}")?;
    Ok(())
}

pub fn note(db: &mut Board, action: &str, task: Option<u32>, stage: &str, message: &str) {
    let _ = write(db, action, task, stage, message);
}

/// Newest failures, oldest first, reading only the tail bytes needed.
pub fn read(db: &Board, most: usize) -> Result<Vec<Value>> {
    if most == 0 { return Ok(Vec::new()); }
    let path = file(db);
    if upath::is_symlink_or_reparse(&path) { return Ok(Vec::new()); }
    let len = match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => m.len(),
        Ok(_) => return Ok(Vec::new()),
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
    let path = file(db);
    ensure!(!upath::is_symlink_or_reparse(&path), "Refusing to remove symlinked errors.jsonl");
    match fs::remove_file(path) { Ok(()) => Ok(true), Err(e) if e.kind() == ErrorKind::NotFound => Ok(false), Err(e) => Err(e.into()) }
}
