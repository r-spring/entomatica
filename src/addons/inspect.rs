//! Bounded pull-only inspection handlers for `inspect.ondemand`.
//!
//! Never streams transcripts or diffs continuously; every output passes `vault::redact_display`
//! and strict workspace containment checks.

use super::manifest;
use crate::agents;
use crate::board::Board;
use crate::session;
use crate::util::{fsx, path, proc as uproc, text};
use crate::vault::redact_display;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::time::Duration;

const MAX_DIFF_BYTES: usize = 128 * 1024;
const MAX_TERM_BYTES: usize = 128 * 1024;
const MAX_TOOL_TEXT_BYTES: usize = 16 * 1024;
const MAX_CONVERSATION_LIMIT: usize = 100;
const DEFAULT_CONVERSATION_LIMIT: usize = 50;
const MAX_TERMINAL_LINES: usize = 2_000;
const DEFAULT_TERMINAL_LINES: usize = 200;

fn task_meta(board: &Board, task_id: u32) -> Result<(String, bool)> {
    let row: Option<(String, bool)> = board
        .conn()
        .query_row(
            "SELECT state, isolated FROM tasks WHERE id=?1",
            [task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    row.with_context(|| format!("Unknown task #{task_id}"))
}

fn is_live_state(state: &str) -> bool {
    matches!(state, "starting" | "running" | "interrupted")
}

fn task_root(board: &Board, task_id: u32, isolated: bool) -> std::path::PathBuf {
    let wt = session::folder(&board.project, task_id);
    if isolated && wt.is_dir() {
        wt
    } else {
        board.project.clone()
    }
}

fn clip_redacted(raw: &str, max_bytes: usize) -> (String, bool) {
    let safe = redact_display(raw);
    if safe.len() <= max_bytes {
        return (safe, false);
    }
    let mut end = max_bytes;
    while end > 0 && !safe.is_char_boundary(end) {
        end -= 1;
    }
    (safe[..end].to_owned(), true)
}

pub(crate) fn conversation(board: &Board, params: &Value) -> Result<Value> {
    let task_id = u32::try_from(
        params
            .get("task_id")
            .and_then(Value::as_u64)
            .context("inspect.conversation requires task_id")?,
    )
    .context("Invalid task_id")?;
    let (state, _) = task_meta(board, task_id)?;
    let live = is_live_state(&state);

    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_CONVERSATION_LIMIT, |n| (n as usize).clamp(1, MAX_CONVERSATION_LIMIT));
    let offset = params
        .get("cursor")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);

    let chosen_agent = match params.get("agent_id").and_then(Value::as_str) {
        Some(a) if !a.trim().is_empty() => a.trim().to_owned(),
        _ => {
            let list = agents::list(board, task_id, live);
            match list.first().and_then(|v| v.get("id")).and_then(Value::as_str) {
                Some(id) => id.to_owned(),
                None => {
                    return Ok(json!({
                        "entries": [],
                        "next": null,
                        "truncated": false
                    }));
                }
            }
        }
    };

    let all_entries = agents::log(board, task_id, live, &chosen_agent)?;
    let total = all_entries.len();
    let start = offset.min(total);
    let end = start.saturating_add(limit).min(total);
    let mut truncated = false;
    let mut out = Vec::with_capacity(end - start);

    for (idx, e) in all_entries[start..end].iter().enumerate() {
        let (safe_text, cut) = clip_redacted(&e.text, MAX_TOOL_TEXT_BYTES);
        truncated |= cut;
        out.push(json!({
            "o": start + idx,
            "i": idx,
            "at": e.at,
            "kind": e.kind,
            "name": redact_display(&e.name),
            "call": e.call,
            "text": safe_text,
            "error": e.error,
            "size": e.text.len()
        }));
    }

    let next = if end < total {
        Some(end.to_string())
    } else {
        None
    };

    Ok(json!({
        "entries": out,
        "next": next,
        "truncated": truncated
    }))
}

pub(crate) fn terminal(board: &Board, params: &Value) -> Result<Value> {
    let task_id = u32::try_from(
        params
            .get("task_id")
            .and_then(Value::as_u64)
            .context("inspect.terminal requires task_id")?,
    )
    .context("Invalid task_id")?;
    let (state, _) = task_meta(board, task_id)?;
    let live = is_live_state(&state);
    let want = params
        .get("lines")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_TERMINAL_LINES, |n| (n as usize).clamp(1, MAX_TERMINAL_LINES));

    let proc_file = board.processes(task_id);
    if !proc_file.is_file() || path::is_symlink_or_reparse(&proc_file) {
        return Ok(json!({
            "lines": [],
            "redacted": true,
            "live": live,
            "note": "No held terminal output recorded for this task"
        }));
    }

    let raw_lines = fsx::read_tail_lines(&proc_file, MAX_TERM_BYTES)?;
    let mut formatted = Vec::with_capacity(raw_lines.len().min(want));
    let skip = raw_lines.len().saturating_sub(want);
    for line in raw_lines.into_iter().skip(skip) {
        let pretty = if let Ok(v) = serde_json::from_str::<Value>(&line) {
            let ev = v.get("e").and_then(Value::as_str).unwrap_or("event");
            let name = v.get("name").and_then(Value::as_str).unwrap_or("");
            let cmd = v.get("cmd").and_then(Value::as_str).unwrap_or("");
            let exit = v.get("exit").and_then(Value::as_i64);
            match (ev, exit) {
                ("start", _) => format!("[start] {name} {cmd}"),
                ("end", Some(code)) => format!("[end] exit={code} {}", v.get("id").and_then(Value::as_str).unwrap_or("")),
                _ => format!("[{ev}] {name} {cmd}"),
            }
        } else {
            line
        };
        let (safe, _) = clip_redacted(&pretty, 4_096);
        formatted.push(safe);
    }

    Ok(json!({
        "lines": formatted,
        "redacted": true,
        "live": live
    }))
}

pub(crate) fn tool(board: &Board, params: &Value) -> Result<Value> {
    let task_id = u32::try_from(
        params
            .get("task_id")
            .and_then(Value::as_u64)
            .context("inspect.tool requires task_id")?,
    )
    .context("Invalid task_id")?;
    let call_id = params
        .get("call_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .context("inspect.tool requires a valid call_id")?;
    let (state, _) = task_meta(board, task_id)?;
    let live = is_live_state(&state);

    for agent_val in agents::list(board, task_id, live) {
        let Some(agent_id) = agent_val.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Ok(entries) = agents::log(board, task_id, live, agent_id) else {
            continue;
        };
        let mut tool_entry = None;
        let mut result_entry = None;
        for e in &entries {
            if e.call == call_id {
                if e.kind == "tool" && tool_entry.is_none() {
                    tool_entry = Some(e);
                } else if e.kind == "result" && result_entry.is_none() {
                    result_entry = Some(e);
                }
            }
        }
        if let Some(te) = tool_entry {
            let (input_redacted, cut_in) = clip_redacted(&te.text, MAX_TOOL_TEXT_BYTES);
            let (output_redacted, cut_out, error) = match result_entry {
                Some(re) => {
                    let (o, c) = clip_redacted(&re.text, MAX_TOOL_TEXT_BYTES);
                    (o, c, re.error || te.error)
                }
                None => (String::new(), false, te.error),
            };
            let duration_ms = match (te.at, result_entry.and_then(|r| r.at)) {
                (Some(a), Some(b)) if b >= a => Some(b.saturating_sub(a).saturating_mul(1_000)),
                _ => None,
            };
            return Ok(json!({
                "call_id": call_id,
                "name": redact_display(&te.name),
                "input_redacted": input_redacted,
                "output_redacted": output_redacted,
                "error": error,
                "duration_ms": duration_ms,
                "truncated": cut_in || cut_out
            }));
        }
    }
    bail!("not_found")
}

pub(crate) fn file_diff(board: &Board, params: &Value) -> Result<Value> {
    let task_id = u32::try_from(
        params
            .get("task_id")
            .and_then(Value::as_u64)
            .context("inspect.file_diff requires task_id")?,
    )
    .context("Invalid task_id")?;
    let rel = params
        .get("path")
        .and_then(Value::as_str)
        .context("inspect.file_diff requires path")?;
    ensure!(
        manifest::valid_rel_path(rel),
        "Path must be a safe relative path inside the task workspace"
    );

    let (_, isolated) = task_meta(board, task_id)?;
    let root = task_root(board, task_id, isolated);
    let target = root.join(rel);
    ensure!(
        !path::is_symlink_or_reparse(&target),
        "Refusing to diff symlink or reparse point"
    );
    ensure!(
        path::path_inside(&target, &root),
        "Requested file path escapes the task workspace"
    );

    let mut cmd = uproc::git_cmd(&root);
    cmd.args(["diff", "--no-color", "--", rel]);
    let res = uproc::run_with_timeout(&mut cmd, None, Duration::from_secs(10), MAX_DIFF_BYTES + 1)?;
    ensure!(
        res.success(),
        "Could not compute diff for {rel}"
    );

    let raw = String::from_utf8_lossy(&res.stdout);
    let mut status = "modified";
    let mut hunks = Vec::new();
    let mut bytes_used = 0usize;
    let mut truncated = res.stdout_truncated;

    for line in raw.lines() {
        if line.starts_with("new file mode") {
            status = "added";
        } else if line.starts_with("deleted file mode") {
            status = "deleted";
        }
        let safe = redact_display(text::strip_bom(line));
        bytes_used = bytes_used.saturating_add(safe.len().saturating_add(1));
        if bytes_used > MAX_DIFF_BYTES {
            truncated = true;
            break;
        }
        hunks.push(safe);
    }

    Ok(json!({
        "path": rel,
        "status": status,
        "hunks": hunks,
        "truncated": truncated
    }))
}
