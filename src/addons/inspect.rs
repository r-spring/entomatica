//! Bounded pull-only inspection handlers for `inspect.ondemand`.
//!
//! Never streams transcripts or diffs continuously; every output passes `vault::redact_display`
//! and strict workspace/local path safety checks. Covers main task sessions AND subagents across
//! Claude, Codex, Grok, and Antigravity transcripts, plus board-database fallbacks.

use super::manifest;
use super::shell_paths;
use crate::agents::{self, Entry};
use crate::attach;
use crate::board::Board;
use crate::session;
use crate::transcripts::{self, ProviderKind};
use crate::util::{fsx, path as upath, proc as uproc, redact::redact_text, text};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const MAX_DIFF_BYTES: usize = 128 * 1024;
const MAX_TERM_BYTES: usize = 128 * 1024;
const MAX_TOOL_TEXT_BYTES: usize = 16 * 1024;
const MAX_EDIT_DIFF_BYTES: usize = 16 * 1024;
const MAX_CONVERSATION_LIMIT: usize = 200;
const DEFAULT_CONVERSATION_LIMIT: usize = 50;
const MAX_TERMINAL_LINES: usize = 2_000;
const DEFAULT_TERMINAL_LINES: usize = 200;
const MAX_TERMINAL_COMMANDS: usize = 100;
const MAX_THOUGHTS: usize = 40;
const MAX_THOUGHT_CHARS: usize = 12_000;
const MAX_THOUGHTS_TOTAL_CHARS: usize = 60_000;
const MAX_HISTORY_EDITS: usize = 100;
const DEFAULT_HISTORY_LIMIT: usize = 50;
const MAX_HISTORY_TASKS: usize = 50;
const MAX_SUBAGENT_FILES: usize = 256;
const MAX_REPLAY_RECORDS: usize = 2_000;
const DEFAULT_REPLAY_LIMIT: usize = 500;
const TRANSCRIPT_READ_CAP_BYTES: u64 = 16 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone)]
struct TaskRow {
    title: String,
    state: String,
    isolated: bool,
    provider: String,
    model: String,
    effort: String,
    session: String,
    created: i64,
    began: Option<i64>,
    updated: i64,
}

fn load_task_row(board: &Board, task_id: u32) -> Result<TaskRow> {
    let row: Option<TaskRow> = board
        .conn()
        .query_row(
            "SELECT title, state, isolated, provider, model, effort, session, created, began, updated FROM tasks WHERE id=?1",
            [task_id],
            |r| {
                Ok(TaskRow {
                    title: r.get(0)?,
                    state: r.get(1)?,
                    isolated: r.get(2)?,
                    provider: r.get(3)?,
                    model: r.get(4)?,
                    effort: r.get(5)?,
                    session: r.get(6)?,
                    created: r.get(7)?,
                    began: r.get(8)?,
                    updated: r.get(9)?,
                })
            },
        )
        .ok();
    row.with_context(|| format!("Unknown task #{task_id}"))
}

fn is_live_state(state: &str) -> bool {
    matches!(state, "starting" | "running" | "interrupted")
}

fn task_root(board: &Board, task_id: u32, isolated: bool) -> PathBuf {
    let wt = session::folder(&board.project, task_id);
    if isolated && wt.is_dir() {
        wt
    } else {
        board.project.clone()
    }
}

fn clip_redacted(raw: &str, max_bytes: usize) -> (String, bool) {
    let safe = redact_text(raw);
    if safe.len() <= max_bytes {
        return (safe, false);
    }
    let mut end = max_bytes;
    while end > 0 && !safe.is_char_boundary(end) {
        end -= 1;
    }
    (safe[..end].to_owned(), true)
}

fn clip_chars_ellipsis(raw: &str, max_chars: usize) -> (String, bool) {
    let count = raw.chars().count();
    if count <= max_chars {
        return (raw.to_owned(), false);
    }
    let take = max_chars.saturating_sub(1);
    let mut out: String = raw.chars().take(take).collect();
    while out.ends_with(|c: char| c.is_whitespace()) {
        out.pop();
    }
    out.push('\u{2026}');
    (out, true)
}

fn locate_main_transcript(board: &Board, task_id: u32) -> Option<(ProviderKind, PathBuf)> {
    let (kind, path) = agents::locate_transcript(board, task_id)?;
    let chosen = if kind == ProviderKind::Antigravity {
        let full = path.with_file_name("transcript_full.jsonl");
        if full.is_file() && !upath::is_symlink_or_reparse(&full) {
            full
        } else {
            path
        }
    } else {
        path
    };
    if upath::is_unc_path(&chosen) || upath::is_symlink_or_reparse(&chosen) || !chosen.is_file() {
        return None;
    }
    Some((kind, chosen))
}

fn is_main_agent_selector(agent_id: Option<&str>, task_id: u32) -> bool {
    match agent_id.map(str::trim) {
        None | Some("") | Some("main") => true,
        Some(s) => s == format!("task:{task_id}") || s == format!("#{task_id}"),
    }
}

fn tool_key(name: &str) -> String {
    name.bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| (b as char).to_ascii_lowercase())
        .collect()
}

fn is_shell_tool(name: &str) -> bool {
    matches!(
        tool_key(name).as_str(),
        "bash"
            | "powershell"
            | "runcommand"
            | "runterminalcommand"
            | "execcommand"
            | "shellcommand"
            | "shell"
            | "commandexecution"
            | "localshellcall"
            | "runshellcommand"
    )
}

fn classify_tool(name: &str) -> (&'static str, Option<String>, Option<String>) {
    if let Some((server, method)) = name
        .strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
    {
        if !server.is_empty() && !method.is_empty() {
            return ("mcp", Some(server.to_owned()), Some(method.to_owned()));
        }
    }
    if is_shell_tool(name) {
        return ("shell", None, None);
    }
    let key = tool_key(name);
    if matches!(
        key.as_str(),
        "read"
            | "readfile"
            | "viewfile"
            | "viewfileoutline"
            | "viewcodeitem"
            | "write"
            | "edit"
            | "multiedit"
            | "notebookedit"
            | "writefile"
            | "writetofile"
            | "editfile"
            | "replace"
            | "replacefilecontent"
            | "multireplacefilecontent"
            | "applypatch"
            | "filechange"
    ) {
        return ("file", None, None);
    }
    if matches!(
        key.as_str(),
        "grep"
            | "grepsearch"
            | "glob"
            | "findbyname"
            | "ls"
            | "listdir"
            | "webfetch"
            | "websearch"
            | "searchweb"
            | "readurlcontent"
    ) {
        return ("search", None, None);
    }
    ("tool", None, None)
}

// ---------- Transcript parsing (entries, thoughts, tool calls, commands, edits, context) ----------

#[derive(Clone)]
struct ThoughtItem {
    at: Option<u64>,
    text: String,
}

#[derive(Clone)]
struct ToolCallRecord {
    call_id: String,
    name: String,
    input: Value,
    output: Option<String>,
    structured_patch: Option<String>,
    error: bool,
    started_at: Option<u64>,
    ended_at: Option<u64>,
    cwd: Option<String>,
}

#[derive(Clone)]
struct ContextSample {
    at: Option<u64>,
    used_tokens: u64,
    limit_tokens: Option<u64>,
    model: Option<String>,
    effort: Option<String>,
}

#[derive(Default)]
struct ParsedTranscript {
    entries: Vec<Entry>,
    thoughts: Vec<ThoughtItem>,
    recorded_thoughts: u64,
    unrecorded_thoughts: u64,
    calls: Vec<ToolCallRecord>,
    contexts: Vec<ContextSample>,
    model: Option<String>,
    effort: Option<String>,
    truncated_file: bool,
}

fn format_structured_patch_hunks(hunks: &Value) -> Option<String> {
    let arr = hunks.as_array()?;
    let mut parts = Vec::new();
    for h in arr {
        let Some(lines) = h.get("lines").and_then(Value::as_array) else {
            continue;
        };
        let old_start = h.get("oldStart").and_then(Value::as_u64).unwrap_or(1);
        let old_lines = h.get("oldLines").and_then(Value::as_u64).unwrap_or(0);
        let new_start = h.get("newStart").and_then(Value::as_u64).unwrap_or(1);
        let new_lines = h.get("newLines").and_then(Value::as_u64).unwrap_or(0);
        let mut block = format!("@@ -{old_start},{old_lines} +{new_start},{new_lines} @@");
        for l in lines {
            if let Some(s) = l.as_str() {
                block.push('\n');
                block.push_str(s);
            }
        }
        parts.push(block);
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn diff_before_after(before: Option<&str>, after: Option<&str>) -> Option<String> {
    let mut out = String::new();
    if let Some(b) = before.filter(|s| !s.is_empty()) {
        for line in b.lines() {
            out.push('-');
            out.push_str(line);
            out.push('\n');
        }
    }
    if let Some(a) = after.filter(|s| !s.is_empty()) {
        for line in a.lines() {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
    }
    let trimmed = out.trim_end_matches('\n').to_owned();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn patch_from_tool_input(name: &str, input: &Value) -> Option<String> {
    let key = tool_key(name);
    if matches!(key.as_str(), "applypatch" | "filechange") {
        if let Some(s) = input
            .as_str()
            .or_else(|| input.get("input").and_then(Value::as_str))
            .or_else(|| input.get("patch").and_then(Value::as_str))
        {
            if !s.trim().is_empty() {
                return Some(s.to_owned());
            }
        }
    }
    // Check replacement lists (`edits`, `ReplacementChunks`, `Edits`) or single edit object
    let list_owned;
    let items: &[Value] = if let Some(arr) = input
        .get("edits")
        .or_else(|| input.get("ReplacementChunks"))
        .or_else(|| input.get("Edits"))
        .and_then(Value::as_array)
    {
        arr.as_slice()
    } else {
        list_owned = [input.clone()];
        &list_owned
    };
    let mut chunks = Vec::new();
    for item in items {
        let before = ["old_string", "old_str", "TargetContent", "Target"]
            .iter()
            .find_map(|k| item.get(*k).and_then(Value::as_str));
        let after = ["new_string", "new_str", "ReplacementContent", "Replacement"]
            .iter()
            .find_map(|k| item.get(*k).and_then(Value::as_str));
        if let Some(d) = diff_before_after(before, after) {
            chunks.push(d);
        }
    }
    if !chunks.is_empty() {
        return Some(chunks.join("\n"));
    }
    if matches!(key.as_str(), "write" | "writefile" | "writetofile") {
        let content = ["content", "CodeContent", "Content", "new_source"]
            .iter()
            .find_map(|k| input.get(*k).and_then(Value::as_str));
        return diff_before_after(None, content);
    }
    None
}

fn format_input_text(input: &Value) -> String {
    match input {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

fn record_thought(parsed: &mut ParsedTranscript, at: Option<u64>, text_raw: &str) {
    let cleaned = text_raw.replace("\r\n", "\n").trim().to_owned();
    if cleaned.is_empty() {
        parsed.unrecorded_thoughts = parsed.unrecorded_thoughts.saturating_add(1);
    } else {
        parsed.recorded_thoughts = parsed.recorded_thoughts.saturating_add(1);
        parsed.thoughts.push(ThoughtItem { at, text: cleaned });
    }
}

fn read_jsonl_bounded(path: &Path, mut on_value: impl FnMut(&Value)) -> Result<bool> {
    ensure!(
        !upath::is_unc_path(path) && !upath::is_symlink_or_reparse(path),
        "Refusing to read unsafe transcript path"
    );
    let mut file = File::open(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let len = file.metadata()?.len();
    let truncated = len > TRANSCRIPT_READ_CAP_BYTES;
    if truncated {
        file.seek(SeekFrom::Start(len - TRANSCRIPT_READ_CAP_BYTES))?;
    }
    let mut reader = BufReader::new(file.take(TRANSCRIPT_READ_CAP_BYTES));
    let mut line = String::new();
    let mut skip_first = truncated;
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        if skip_first {
            skip_first = false;
            continue;
        }
        if line.len() > MAX_LINE_BYTES {
            continue;
        }
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            on_value(&v);
        }
    }
    Ok(truncated)
}

fn parse_transcript_file(kind: ProviderKind, path: &Path) -> Result<ParsedTranscript> {
    let mut out = ParsedTranscript::default();
    let mut call_index: HashMap<String, usize> = HashMap::new();
    let mut agy_pending_step: HashMap<i64, usize> = HashMap::new();
    let mut current_cwd: Option<String> = None;

    let truncated = read_jsonl_bounded(path, |v| {
        let at = agents::time(v);
        if let Some(c) = v
            .get("cwd")
            .or_else(|| v.get("payload").and_then(|p| p.get("cwd")))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            current_cwd = Some(c.to_owned());
        }

        match kind {
            ProviderKind::Claude => {
                let row_type = v.get("type").and_then(Value::as_str).unwrap_or("");
                if row_type == "system"
                    && v.get("subtype").and_then(Value::as_str) == Some("compact_boundary")
                {
                    out.entries.push(Entry {
                        at,
                        kind: "note",
                        text: "Its context was compacted".to_owned(),
                        ..Entry::default()
                    });
                    return;
                }
                if !matches!(row_type, "user" | "assistant") {
                    return;
                }
                let msg = &v["message"];
                let single;
                let parts: &[Value] = match &msg["content"] {
                    Value::Array(p) => p,
                    Value::String(t) => {
                        single = [json!({ "type": "text", "text": t })];
                        &single
                    }
                    _ => &[],
                };
                if row_type == "user" {
                    let results_count = parts
                        .iter()
                        .filter(|p| p.get("type").and_then(Value::as_str) == Some("tool_result"))
                        .count();
                    let native = (results_count == 1).then(|| &v["toolUseResult"]);
                    for part in parts {
                        if part.get("type").and_then(Value::as_str) == Some("tool_result") {
                            let call_id = part
                                .get("tool_use_id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            let body = agents::words(&part["content"]);
                            let is_err = part.get("is_error").and_then(Value::as_bool) == Some(true);
                            out.entries.push(Entry {
                                at,
                                kind: "result",
                                call: call_id.clone(),
                                text: body.clone(),
                                error: is_err,
                                ..Entry::default()
                            });
                            if let Some(&idx) = call_index.get(&call_id) {
                                let rec = &mut out.calls[idx];
                                rec.output = Some(body);
                                rec.error |= is_err;
                                rec.ended_at = at.or(rec.ended_at);
                                if let Some(nat) = native {
                                    if let Some(sp) = nat
                                        .get("structuredPatch")
                                        .and_then(format_structured_patch_hunks)
                                    {
                                        rec.structured_patch = Some(sp);
                                    } else if rec.structured_patch.is_none() {
                                        let orig = nat.get("originalFile").and_then(Value::as_str);
                                        let cont = nat.get("content").and_then(Value::as_str);
                                        if let Some(d) = diff_before_after(orig, cont) {
                                            rec.structured_patch = Some(d);
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        let text_s = agents::words(&json!([part]));
                        if text_s.trim_start().starts_with("[Request interrupted") {
                            out.entries.push(Entry {
                                at,
                                kind: "note",
                                text: text_s,
                                ..Entry::default()
                            });
                        } else if v.get("isMeta").and_then(Value::as_bool) == Some(true) {
                            if !text_s.trim().is_empty() {
                                out.entries.push(Entry {
                                    at,
                                    kind: "note",
                                    text: text_s,
                                    ..Entry::default()
                                });
                            }
                        } else if !text_s.trim().is_empty() {
                            out.entries.push(Entry {
                                at,
                                kind: "prompt",
                                text: text_s,
                                ..Entry::default()
                            });
                        }
                    }
                    return;
                }

                // Assistant message
                if let Some(m) = msg
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && *s != "<synthetic>")
                {
                    out.model = Some(m.to_owned());
                }
                if let Some(ef) = v.get("effort").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    out.effort = Some(ef.to_owned());
                }
                if let Some(u) = msg.get("usage").and_then(Value::as_object) {
                    let sum = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"]
                        .iter()
                        .filter_map(|k| u.get(*k).and_then(Value::as_u64))
                        .sum::<u64>();
                    if sum > 0 {
                        out.contexts.push(ContextSample {
                            at,
                            used_tokens: sum,
                            limit_tokens: None,
                            model: out.model.clone(),
                            effort: out.effort.clone(),
                        });
                    }
                }
                let is_api_err = v.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true);
                for part in parts {
                    match part.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            let t = part.get("text").and_then(Value::as_str).unwrap_or("");
                            if !t.trim().is_empty() {
                                out.entries.push(Entry {
                                    at,
                                    kind: "text",
                                    text: t.to_owned(),
                                    error: is_api_err,
                                    ..Entry::default()
                                });
                            }
                        }
                        "thinking" => {
                            let t = part.get("thinking").and_then(Value::as_str).unwrap_or("");
                            record_thought(&mut out, at, t);
                            if !t.trim().is_empty() {
                                out.entries.push(Entry {
                                    at,
                                    kind: "thinking",
                                    text: t.to_owned(),
                                    ..Entry::default()
                                });
                            }
                        }
                        "redacted_thinking" => {
                            out.unrecorded_thoughts = out.unrecorded_thoughts.saturating_add(1);
                        }
                        "tool_use" | "server_tool_use" => {
                            let name = part
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            let call_id = part
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            let input = part.get("input").cloned().unwrap_or(Value::Null);
                            let patch = patch_from_tool_input(&name, &input);
                            out.entries.push(Entry {
                                at,
                                kind: "tool",
                                name: name.clone(),
                                call: call_id.clone(),
                                text: format_input_text(&input),
                                error: is_api_err,
                            });
                            let idx = out.calls.len();
                            out.calls.push(ToolCallRecord {
                                call_id: call_id.clone(),
                                name,
                                input,
                                output: None,
                                structured_patch: patch,
                                error: is_api_err,
                                started_at: at,
                                ended_at: None,
                                cwd: current_cwd.clone(),
                            });
                            if !call_id.is_empty() {
                                call_index.insert(call_id, idx);
                            }
                        }
                        _ => {}
                    }
                }
            }

            ProviderKind::Codex => {
                let row_type = v.get("type").and_then(Value::as_str).unwrap_or("");
                let p = &v["payload"];
                let p_type = p.get("type").and_then(Value::as_str).unwrap_or("");
                match (row_type, p_type) {
                    ("turn_context", _) => {
                        if let Some(m) = p.get("model").and_then(Value::as_str) {
                            out.model = Some(m.to_owned());
                        }
                        if let Some(ef) = p
                            .get("effort")
                            .or_else(|| p.get("reasoning_effort"))
                            .and_then(Value::as_str)
                        {
                            out.effort = Some(ef.to_owned());
                        }
                    }
                    ("compacted", _) => {
                        out.entries.push(Entry {
                            at,
                            kind: "note",
                            text: "Its context was compacted".to_owned(),
                            ..Entry::default()
                        });
                    }
                    ("event_msg", "token_count") => {
                        if let Some(info) = p.get("info") {
                            let used = info
                                .get("last_token_usage")
                                .and_then(|u| u.get("total_tokens"))
                                .and_then(Value::as_u64);
                            let limit = info.get("model_context_window").and_then(Value::as_u64);
                            if let Some(u) = used.filter(|&n| n > 0) {
                                out.contexts.push(ContextSample {
                                    at,
                                    used_tokens: u,
                                    limit_tokens: limit,
                                    model: out.model.clone(),
                                    effort: out.effort.clone(),
                                });
                            }
                        }
                    }
                    ("event_msg", "item_completed") => {
                        let item = &p["item"];
                        match item.get("type").and_then(Value::as_str).unwrap_or("") {
                            "CommandExecution" => {
                                let cmd = item
                                    .get("command")
                                    .and_then(shell_paths::command_line_from_value)
                                    .unwrap_or_else(|| agents::words(&item["command"]));
                                let call_id = item
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned();
                                let output_s = item
                                    .get("aggregated_output")
                                    .or_else(|| item.get("output"))
                                    .map(agents::words);
                                let exit_err = item
                                    .get("exit_code")
                                    .and_then(Value::as_i64)
                                    .is_some_and(|c| c != 0);
                                if !cmd.is_empty() {
                                    let idx = out.calls.len();
                                    out.calls.push(ToolCallRecord {
                                        call_id: call_id.clone(),
                                        name: "CommandExecution".to_owned(),
                                        input: json!({ "command": cmd, "cwd": item.get("cwd") }),
                                        output: output_s,
                                        structured_patch: None,
                                        error: exit_err,
                                        started_at: at,
                                        ended_at: at,
                                        cwd: item
                                            .get("cwd")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned)
                                            .or_else(|| current_cwd.clone()),
                                    });
                                    if !call_id.is_empty() {
                                        call_index.insert(call_id, idx);
                                    }
                                }
                            }
                            "FileChange" => {
                                let call_id = item
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned();
                                let idx = out.calls.len();
                                out.calls.push(ToolCallRecord {
                                    call_id: call_id.clone(),
                                    name: "FileChange".to_owned(),
                                    input: json!({ "changes": item["changes"] }),
                                    output: None,
                                    structured_patch: None,
                                    error: item.get("status").and_then(Value::as_str)
                                        == Some("failed"),
                                    started_at: at,
                                    ended_at: at,
                                    cwd: current_cwd.clone(),
                                });
                                if !call_id.is_empty() {
                                    call_index.insert(call_id, idx);
                                }
                            }
                            _ => {}
                        }
                    }
                    ("response_item", "message") => {
                        let t = agents::words(&p["content"]);
                        match p.get("role").and_then(Value::as_str).unwrap_or("") {
                            "assistant" if !t.trim().is_empty() => out.entries.push(Entry {
                                at,
                                kind: "text",
                                text: t,
                                ..Entry::default()
                            }),
                            "user"
                                if !t.trim().is_empty()
                                    && !t.starts_with("# AGENTS.md instructions")
                                    && !t.trim_start().starts_with("<environment_context>") =>
                            {
                                out.entries.push(Entry {
                                    at,
                                    kind: "prompt",
                                    text: t,
                                    ..Entry::default()
                                });
                            }
                            _ => {}
                        }
                    }
                    ("response_item", "reasoning") => {
                        let summary = agents::words(&p["summary"]);
                        record_thought(&mut out, at, &summary);
                        if !summary.trim().is_empty() {
                            out.entries.push(Entry {
                                at,
                                kind: "thinking",
                                text: summary,
                                ..Entry::default()
                            });
                        }
                    }
                    (
                        "response_item",
                        "function_call"
                        | "custom_tool_call"
                        | "local_shell_call"
                        | "web_search_call"
                        | "tool_search_call",
                    ) => {
                        let input = agents::arguments(
                            ["arguments", "input", "action"]
                                .iter()
                                .find_map(|k| p.get(*k)),
                        );
                        let name = p
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| p_type.trim_end_matches("_call"))
                            .to_owned();
                        let call_id = p
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let patch = patch_from_tool_input(&name, &input);
                        out.entries.push(Entry {
                            at,
                            kind: "tool",
                            name: name.clone(),
                            call: call_id.clone(),
                            text: format_input_text(&input),
                            error: false,
                        });
                        let idx = out.calls.len();
                        out.calls.push(ToolCallRecord {
                            call_id: call_id.clone(),
                            name,
                            input,
                            output: None,
                            structured_patch: patch,
                            error: false,
                            started_at: at,
                            ended_at: None,
                            cwd: current_cwd.clone(),
                        });
                        if !call_id.is_empty() {
                            call_index.insert(call_id, idx);
                        }
                    }
                    ("response_item", "function_call_output" | "custom_tool_call_output") => {
                        let call_id = p
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let body = match &p["output"] {
                            Value::Object(m) if m.contains_key("content") => {
                                agents::words(&m["content"])
                            }
                            other => agents::words(other),
                        };
                        out.entries.push(Entry {
                            at,
                            kind: "result",
                            call: call_id.clone(),
                            text: body.clone(),
                            ..Entry::default()
                        });
                        if let Some(&idx) = call_index.get(&call_id) {
                            out.calls[idx].output = Some(body);
                            out.calls[idx].ended_at = at.or(out.calls[idx].ended_at);
                        }
                    }
                    _ => {}
                }
            }

            ProviderKind::Grok => {
                // Support both chat_history.jsonl and updates.jsonl (session/update)
                if v.get("method").and_then(Value::as_str) == Some("session/update") {
                    if let Some(upd) = v.get("params").and_then(|p| p.get("update")) {
                        let kind_u = upd
                            .get("sessionUpdate")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if matches!(kind_u, "tool_call" | "tool_call_update") {
                            let call_id = upd
                                .get("toolCallId")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            let name = upd
                                .get("title")
                                .or_else(|| upd.get("kind"))
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_owned();
                            let input = upd.get("rawInput").cloned().unwrap_or(Value::Null);
                            let mut patch = patch_from_tool_input(&name, &input);
                            if let Some(arr) = upd.get("content").and_then(Value::as_array) {
                                let diffs: Vec<String> = arr
                                    .iter()
                                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("diff"))
                                    .filter_map(|b| {
                                        diff_before_after(
                                            b.get("oldText").and_then(Value::as_str),
                                            b.get("newText").and_then(Value::as_str),
                                        )
                                    })
                                    .collect();
                                if !diffs.is_empty() {
                                    patch = Some(diffs.join("\n"));
                                }
                            }
                            let status = upd.get("status").and_then(Value::as_str).unwrap_or("");
                            if let Some(&idx) = call_index.get(&call_id) {
                                let rec = &mut out.calls[idx];
                                if patch.is_some() {
                                    rec.structured_patch = patch;
                                }
                                if let Some(out_v) = upd.get("rawOutput") {
                                    rec.output = Some(agents::words(out_v));
                                }
                                if status == "failed" {
                                    rec.error = true;
                                }
                                if matches!(status, "completed" | "failed") {
                                    rec.ended_at = at.or(rec.ended_at);
                                }
                            } else if !call_id.is_empty() {
                                let idx = out.calls.len();
                                out.calls.push(ToolCallRecord {
                                    call_id: call_id.clone(),
                                    name,
                                    input,
                                    output: upd.get("rawOutput").map(agents::words),
                                    structured_patch: patch,
                                    error: status == "failed",
                                    started_at: at,
                                    ended_at: matches!(status, "completed" | "failed").then_some(at).flatten(),
                                    cwd: current_cwd.clone(),
                                });
                                call_index.insert(call_id, idx);
                            }
                        } else if kind_u == "agent_thought_chunk" {
                            let t = agents::words(&upd["content"]);
                            record_thought(&mut out, at, &t);
                        }
                    }
                    if let Some(tot) = v
                        .get("params")
                        .and_then(|p| p.get("_meta"))
                        .and_then(|m| m.get("totalTokens"))
                        .and_then(Value::as_u64)
                        .filter(|&n| n > 0)
                    {
                        out.contexts.push(ContextSample {
                            at,
                            used_tokens: tot,
                            limit_tokens: None,
                            model: out.model.clone(),
                            effort: out.effort.clone(),
                        });
                    }
                    return;
                }

                match v.get("type").and_then(Value::as_str).unwrap_or("") {
                    "user" => {
                        let t = agents::words(&v["content"]);
                        if !t.trim().is_empty() {
                            out.entries.push(Entry {
                                at,
                                kind: "prompt",
                                text: t,
                                ..Entry::default()
                            });
                        }
                    }
                    "reasoning" => {
                        let summary = agents::words(&v["summary"]);
                        record_thought(&mut out, at, &summary);
                        if !summary.trim().is_empty() {
                            out.entries.push(Entry {
                                at,
                                kind: "thinking",
                                text: summary,
                                ..Entry::default()
                            });
                        }
                    }
                    "assistant" => {
                        if let Some(m) = v.get("model_id").and_then(Value::as_str) {
                            out.model = Some(m.to_owned());
                        }
                        if let Some(ef) = v.get("reasoning_effort").and_then(Value::as_str) {
                            out.effort = Some(ef.to_owned());
                        }
                        let t = agents::words(&v["content"]);
                        if !t.trim().is_empty() {
                            out.entries.push(Entry {
                                at,
                                kind: "text",
                                text: t,
                                ..Entry::default()
                            });
                        }
                        for c in v
                            .get("tool_calls")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                        {
                            let name = c
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            let call_id =
                                c.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
                            let input = agents::arguments(c.get("arguments"));
                            let patch = patch_from_tool_input(&name, &input);
                            out.entries.push(Entry {
                                at,
                                kind: "tool",
                                name: name.clone(),
                                call: call_id.clone(),
                                text: format_input_text(&input),
                                error: false,
                            });
                            let idx = out.calls.len();
                            out.calls.push(ToolCallRecord {
                                call_id: call_id.clone(),
                                name,
                                input,
                                output: None,
                                structured_patch: patch,
                                error: false,
                                started_at: at,
                                ended_at: None,
                                cwd: current_cwd.clone(),
                            });
                            if !call_id.is_empty() {
                                call_index.insert(call_id, idx);
                            }
                        }
                    }
                    "tool_result" => {
                        let call_id = v
                            .get("tool_call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let body = agents::words(&v["content"]);
                        out.entries.push(Entry {
                            at,
                            kind: "result",
                            call: call_id.clone(),
                            text: body.clone(),
                            ..Entry::default()
                        });
                        if let Some(&idx) = call_index.get(&call_id) {
                            out.calls[idx].output = Some(body);
                            out.calls[idx].ended_at = at.or(out.calls[idx].ended_at);
                        }
                    }
                    _ => {}
                }
            }

            ProviderKind::Antigravity => {
                if let Some(m) = v.get("model").and_then(Value::as_str) {
                    out.model = Some(m.to_owned());
                }
                let in_tok = v.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let cache_tok = v
                    .get("cache_read_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let out_tok = v.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                if in_tok + cache_tok + out_tok > 0 {
                    out.contexts.push(ContextSample {
                        at,
                        used_tokens: in_tok + cache_tok + out_tok,
                        limit_tokens: None,
                        model: out.model.clone(),
                        effort: out.effort.clone(),
                    });
                }
                let row_type = v.get("type").and_then(Value::as_str).unwrap_or("");
                let content = agents::words(&v["content"]);
                match row_type {
                    "USER_INPUT" => {
                        if !content.trim().is_empty() {
                            out.entries.push(Entry {
                                at,
                                kind: "prompt",
                                text: content,
                                ..Entry::default()
                            });
                        }
                    }
                    "PLANNER_RESPONSE" => {
                        if let Some(thinking_val) = v.get("thinking").or_else(|| v.get("thought")) {
                            let t = thinking_val.as_str().unwrap_or("");
                            record_thought(&mut out, at, t);
                            if !t.trim().is_empty() {
                                out.entries.push(Entry {
                                    at,
                                    kind: "thinking",
                                    text: t.to_owned(),
                                    ..Entry::default()
                                });
                            }
                        }
                        if !content.trim().is_empty() {
                            out.entries.push(Entry {
                                at,
                                kind: "text",
                                text: content,
                                ..Entry::default()
                            });
                        }
                        let step_idx = v.get("step_index").and_then(Value::as_i64);
                        for (ci, call) in v
                            .get("tool_calls")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .enumerate()
                        {
                            let name = call
                                .get("name")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .or_else(|| {
                                    call.get("function")
                                        .and_then(|f| f.get("name"))
                                        .and_then(Value::as_str)
                                })
                                .unwrap_or("")
                                .to_owned();
                            let call_id = call
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .unwrap_or_else(|| {
                                    step_idx.map_or_else(
                                        || format!("agy-{ci}"),
                                        |s| format!("step-{}", s + ci as i64 + 1),
                                    )
                                });
                            let mut input = agents::arguments(
                                ["args", "input", "arguments"]
                                    .iter()
                                    .find_map(|k| call.get(*k)),
                            );
                            if let Some(map) = input.as_object_mut() {
                                for val in map.values_mut() {
                                    if let Value::String(s) = val {
                                        *s = serde_json::from_str::<String>(s.trim())
                                            .unwrap_or_else(|_| s.trim().to_owned());
                                    }
                                }
                            }
                            let patch = patch_from_tool_input(&name, &input);
                            out.entries.push(Entry {
                                at,
                                kind: "tool",
                                name: name.clone(),
                                call: call_id.clone(),
                                text: format_input_text(&input),
                                error: false,
                            });
                            let idx = out.calls.len();
                            out.calls.push(ToolCallRecord {
                                call_id: call_id.clone(),
                                name,
                                input,
                                output: None,
                                structured_patch: patch,
                                error: false,
                                started_at: at,
                                ended_at: None,
                                cwd: current_cwd.clone(),
                            });
                            call_index.insert(call_id, idx);
                            if let Some(si) = step_idx {
                                agy_pending_step.insert(si + ci as i64 + 1, idx);
                            }
                        }
                    }
                    "CHECKPOINT" => {
                        out.entries.push(Entry {
                            at,
                            kind: "note",
                            text: "Its context was compacted".to_owned(),
                            ..Entry::default()
                        });
                    }
                    "ERROR_MESSAGE" => {
                        let said = agents::words(&v["error"]);
                        out.entries.push(Entry {
                            at,
                            kind: "note",
                            text: if said.is_empty() { content } else { said },
                            error: true,
                            ..Entry::default()
                        });
                    }
                    _ if v.get("source").and_then(Value::as_str) == Some("MODEL") => {
                        let is_err = v.get("status").and_then(Value::as_str) == Some("ERROR")
                            || v.get("error").is_some_and(|e| !e.is_null() && e != false);
                        let mut body = content.as_str();
                        while let Some((_, rest)) = body.split_once('\n').filter(|(h, _)| {
                            h.starts_with("Created At:") || h.starts_with("Completed At:")
                        }) {
                            body = rest;
                        }
                        out.entries.push(Entry {
                            at,
                            kind: "result",
                            text: body.to_owned(),
                            error: is_err,
                            ..Entry::default()
                        });
                        if let Some(si) = v.get("step_index").and_then(Value::as_i64) {
                            if let Some(idx) = agy_pending_step.remove(&si) {
                                out.calls[idx].output = Some(body.to_owned());
                                out.calls[idx].error |= is_err;
                                out.calls[idx].ended_at = at.or(out.calls[idx].ended_at);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    })?;
    out.truncated_file = truncated;
    Ok(out)
}

fn load_board_turn_entries(board: &Board, task_id: u32) -> Vec<Entry> {
    let mut out = Vec::new();
    let Ok(mut stmt) = board.conn().prepare(
        "SELECT at, prompt, reply, replied FROM turns WHERE task=?1 ORDER BY id ASC LIMIT 200",
    ) else {
        return out;
    };
    let Ok(rows) = stmt.query_map([task_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<i64>>(3)?,
        ))
    }) else {
        return out;
    };
    for row in rows.flatten() {
        let (at_i, prompt, reply, replied_i) = row;
        let at = u64::try_from(at_i).ok();
        let replied = replied_i.and_then(|v| u64::try_from(v).ok()).or(at);
        if !prompt.trim().is_empty() {
            out.push(Entry {
                at,
                kind: "prompt",
                text: prompt,
                ..Entry::default()
            });
        }
        if !reply.trim().is_empty() {
            out.push(Entry {
                at: replied,
                kind: "text",
                text: reply,
                ..Entry::default()
            });
        }
    }
    out
}

fn build_thoughts_payload(thoughts: &[ThoughtItem]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut total_chars = 0usize;
    for item in thoughts.iter().rev() {
        if out.len() >= MAX_THOUGHTS {
            break;
        }
        let safe = redact_text(&item.text);
        let (clipped, cut) = clip_chars_ellipsis(&safe, MAX_THOUGHT_CHARS);
        let len = clipped.chars().count();
        if !out.is_empty() && total_chars.saturating_add(len) > MAX_THOUGHTS_TOTAL_CHARS {
            break;
        }
        total_chars = total_chars.saturating_add(len);
        let mut obj = json!({
            "at": item.at,
            "text": clipped,
        });
        if cut {
            obj["cut"] = json!(true);
        }
        out.push(obj);
    }
    out
}

// ---------- 1. inspect.conversation ----------

pub(crate) fn conversation(board: &Board, params: &Value) -> Result<Value> {
    let task_id = u32::try_from(
        params
            .get("task_id")
            .and_then(Value::as_u64)
            .context("inspect.conversation requires task_id")?,
    )
    .context("Invalid task_id")?;
    let task = load_task_row(board, task_id)?;
    let live = is_live_state(&task.state);

    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_CONVERSATION_LIMIT, |n| {
            (n as usize).clamp(1, MAX_CONVERSATION_LIMIT)
        });
    let direction = params
        .get("direction")
        .and_then(Value::as_str)
        .unwrap_or("forward");
    ensure!(
        matches!(direction, "forward" | "backward"),
        "direction must be 'forward' or 'backward'"
    );
    let cursor_opt = params
        .get("cursor")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<usize>().ok());

    let requested_agent = params
        .get("agent_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (all_entries, thoughts_vec, recorded_thoughts, unrecorded_thoughts, mut truncated) =
        if is_main_agent_selector(requested_agent, task_id) {
            if let Some((kind, path)) = locate_main_transcript(board, task_id) {
                let parsed = parse_transcript_file(kind, &path)?;
                (
                    parsed.entries,
                    parsed.thoughts,
                    parsed.recorded_thoughts,
                    parsed.unrecorded_thoughts,
                    parsed.truncated_file,
                )
            } else {
                let fallback = load_board_turn_entries(board, task_id);
                (fallback, Vec::new(), 0, 0, false)
            }
        } else {
            let agent_id = requested_agent.expect("checked non-empty");
            let entries = agents::log(board, task_id, live, agent_id)?;
            let mut thoughts = Vec::new();
            let mut rec = 0u64;
            let mut unrec = 0u64;
            for e in &entries {
                if e.kind == "thinking" {
                    if e.text.trim().is_empty() {
                        unrec = unrec.saturating_add(1);
                    } else {
                        rec = rec.saturating_add(1);
                        thoughts.push(ThoughtItem {
                            at: e.at,
                            text: e.text.clone(),
                        });
                    }
                }
            }
            (entries, thoughts, rec, unrec, false)
        };

    let total = all_entries.len();
    let (start, end, more, next) = if direction == "backward" {
        let end = cursor_opt.unwrap_or(total).min(total);
        let start = end.saturating_sub(limit);
        let more = start > 0;
        let next = more.then(|| start.to_string());
        (start, end, more, next)
    } else {
        let start = cursor_opt.unwrap_or(0).min(total);
        let end = start.saturating_add(limit).min(total);
        let more = end < total;
        let next = more.then(|| end.to_string());
        (start, end, more, next)
    };

    let mut out = Vec::with_capacity(end.saturating_sub(start));
    for (idx, e) in all_entries[start..end].iter().enumerate() {
        let (safe_text, cut) = clip_redacted(&e.text, MAX_TOOL_TEXT_BYTES);
        truncated |= cut;
        out.push(json!({
            "o": start + idx,
            "i": idx,
            "at": e.at,
            "kind": e.kind,
            "name": redact_text(&e.name),
            "call": e.call,
            "text": safe_text,
            "error": e.error,
            "size": e.text.len()
        }));
    }

    let thoughts = build_thoughts_payload(&thoughts_vec);

    Ok(json!({
        "entries": out,
        "thoughts": thoughts,
        "recorded_thoughts": recorded_thoughts,
        "unrecorded_thoughts": unrecorded_thoughts,
        "direction": direction,
        "more": more,
        "next": next,
        "truncated": truncated
    }))
}

// ---------- 2. inspect.terminal ----------

fn extract_shell_commands(parsed: &ParsedTranscript) -> Vec<Value> {
    let mut cmds = Vec::new();
    for c in &parsed.calls {
        if !is_shell_tool(&c.name) {
            continue;
        }
        let cmd_str = match &c.input {
            Value::String(_) | Value::Array(_) => shell_paths::command_line_from_value(&c.input),
            Value::Object(_) => ["command", "CommandLine", "cmd"]
                .iter()
                .find_map(|k| c.input.get(*k).and_then(shell_paths::command_line_from_value)),
            _ => None,
        };
        let Some(raw_cmd) = cmd_str.filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let (safe_cmd, _) = clip_redacted(&raw_cmd, 4_096);
        let safe_out = c
            .output
            .as_deref()
            .map(|o| clip_redacted(o, MAX_TOOL_TEXT_BYTES).0);
        cmds.push(json!({
            "call_id": (!c.call_id.is_empty()).then_some(c.call_id.as_str()),
            "command": safe_cmd,
            "output": safe_out,
            "error": c.error,
            "at": c.started_at,
            "end": c.ended_at
        }));
    }
    if cmds.len() > MAX_TERMINAL_COMMANDS {
        cmds.drain(0..cmds.len() - MAX_TERMINAL_COMMANDS);
    }
    cmds
}

pub(crate) fn terminal(board: &Board, params: &Value) -> Result<Value> {
    let task_id = u32::try_from(
        params
            .get("task_id")
            .and_then(Value::as_u64)
            .context("inspect.terminal requires task_id")?,
    )
    .context("Invalid task_id")?;
    let task = load_task_row(board, task_id)?;
    let live = is_live_state(&task.state);
    let want = params
        .get("lines")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_TERMINAL_LINES, |n| {
            (n as usize).clamp(1, MAX_TERMINAL_LINES)
        });

    // 1. Extract shell command + stdout/stderr pairs from task transcript (if available).
    let commands = locate_main_transcript(board, task_id)
        .and_then(|(kind, path)| parse_transcript_file(kind, &path).ok())
        .map(|parsed| extract_shell_commands(&parsed))
        .unwrap_or_default();

    // 2. First try live held PTY screen via `crate::attach::screen_at`.
    if let Ok(ep) = board.endpoint(task_id) {
        let pty_rows = u16::try_from(want).unwrap_or(u16::MAX);
        if let Ok(raw_screen) = attach::screen_at(&ep, pty_rows) {
            let mut screen_lines: Vec<String> = raw_screen
                .lines()
                .map(|l| clip_redacted(l, 4_096).0)
                .collect();
            if screen_lines.len() > want {
                screen_lines.drain(0..screen_lines.len() - want);
            }
            if !screen_lines.is_empty() {
                return Ok(json!({
                    "lines": screen_lines,
                    "commands": commands,
                    "source": "pty",
                    "redacted": true,
                    "live": live
                }));
            }
        }
    }

    // 3. If no held PTY screen, synthesize lines from transcript shell command pairs.
    if !commands.is_empty() {
        let mut lines = Vec::new();
        for c in &commands {
            if let Some(cmd) = c.get("command").and_then(Value::as_str) {
                lines.push(format!("$ {cmd}"));
            }
            if let Some(out) = c.get("output").and_then(Value::as_str) {
                for l in out.lines().take(60) {
                    lines.push(clip_redacted(l, 4_096).0);
                }
            }
        }
        if lines.len() > want {
            lines.drain(0..lines.len() - want);
        }
        return Ok(json!({
            "lines": lines,
            "commands": commands,
            "source": "transcript",
            "redacted": true,
            "live": live
        }));
    }

    // 4. Final fallback: process JSONL file if present.
    let proc_file = board.processes(task_id);
    if !proc_file.is_file() || upath::is_symlink_or_reparse(&proc_file) {
        return Ok(json!({
            "lines": [],
            "commands": [],
            "source": "none",
            "redacted": true,
            "live": live,
            "note": "No held terminal screen or recorded shell commands for this task"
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
                ("end", Some(code)) => format!(
                    "[end] exit={code} {}",
                    v.get("id").and_then(Value::as_str).unwrap_or("")
                ),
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
        "commands": [],
        "source": "processes",
        "redacted": true,
        "live": live
    }))
}

// ---------- 3. inspect.tool ----------

fn format_tool_call_response(rec: &ToolCallRecord) -> Value {
    let raw_in = format_input_text(&rec.input);
    let (input_redacted, cut_in) = clip_redacted(&raw_in, MAX_TOOL_TEXT_BYTES);
    let (output_redacted, cut_out) = match &rec.output {
        Some(o) => clip_redacted(o, MAX_TOOL_TEXT_BYTES),
        None => (String::new(), false),
    };
    let (structured_patch, cut_patch) = match &rec.structured_patch {
        Some(p) => {
            let (s, c) = clip_redacted(p, MAX_EDIT_DIFF_BYTES);
            (Some(s), c)
        }
        None => (None, false),
    };
    let duration_ms = match (rec.started_at, rec.ended_at) {
        (Some(a), Some(b)) if b >= a => Some(b.saturating_sub(a).saturating_mul(1_000)),
        _ => None,
    };
    json!({
        "call_id": rec.call_id,
        "name": redact_text(&rec.name),
        "input_redacted": input_redacted,
        "output_redacted": output_redacted,
        "structured_patch": structured_patch,
        "error": rec.error,
        "duration_ms": duration_ms,
        "truncated": cut_in || cut_out || cut_patch
    })
}

fn claude_subagent_paths_for(transcript_path: &Path, session_id: &str) -> Vec<PathBuf> {
    if session_id.is_empty()
        || !session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Vec::new();
    }
    let Some(dir) = transcript_path.parent() else {
        return Vec::new();
    };
    let sub_root = dir.join(session_id).join("subagents");
    if !sub_root.is_dir() || upath::is_symlink_or_reparse(&sub_root) {
        return Vec::new();
    }
    let mut files = Vec::new();
    transcripts::collect_claude_subagent_files(&sub_root, 0, &mut files);
    files.truncate(MAX_SUBAGENT_FILES);
    files
}

fn match_hook_in_calls<'a>(
    calls: &'a [ToolCallRecord],
    want_key: &str,
    hook_at: Option<u64>,
    hint: Option<&str>,
) -> Option<(u64, &'a ToolCallRecord)> {
    let hint_low = hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let mut best: Option<(u64, &'a ToolCallRecord)> = None;
    for rec in calls {
        if tool_key(&rec.name) != want_key {
            continue;
        }
        let dist = match hook_at {
            Some(hat) => {
                let d_start = rec.started_at.map(|t| t.abs_diff(hat));
                let d_end = rec.ended_at.map(|t| t.abs_diff(hat));
                match (d_start, d_end) {
                    (Some(a), Some(b)) => a.min(b),
                    (Some(a), None) | (None, Some(a)) => a,
                    (None, None) => 60,
                }
            }
            None => 0,
        };
        if hook_at.is_some() && dist > 120 {
            continue;
        }
        let mut score = dist.saturating_mul(2);
        if let Some(ref h) = hint_low {
            let text_low = format_input_text(&rec.input).to_ascii_lowercase();
            if !text_low.contains(h) {
                score = score.saturating_add(1);
            }
        }
        if best.is_none_or(|(best_score, _)| score < best_score) {
            best = Some((score, rec));
        }
    }
    best
}

fn resolve_hook_event_tool(
    board: &Board,
    task: &TaskRow,
    task_id: u32,
    call_id: &str,
) -> Option<Value> {
    let id_str = call_id
        .strip_prefix("ev-")
        .or_else(|| call_id.strip_prefix("hook-"))?;
    let event_id: i64 = id_str.parse().ok()?;
    let (at_i, data): (i64, String) = board
        .conn()
        .query_row(
            "SELECT at, data FROM events WHERE id=?1 AND task=?2 AND kind='hook'",
            rusqlite::params![event_id, task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    let v: Value = serde_json::from_str(&data).ok()?;
    let hook_tool = v
        .get("tool")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let ev_name = v.get("event").and_then(Value::as_str).unwrap_or("");
    let about = v
        .get("about")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let did = v
        .get("did")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let file = v
        .get("file")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let command = v
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let hook_at = u64::try_from(at_i).ok();
    let want_key = tool_key(hook_tool);
    let hint = file.or(command).or(about);

    // Try matching the nearest real transcript call by (tool_key, timestamp) first.
    if let Some((kind, main_path)) = locate_main_transcript(board, task_id) {
        let mut best_match: Option<(u64, ToolCallRecord)> = None;
        if let Ok(parsed) = parse_transcript_file(kind, &main_path) {
            if let Some((score, rec)) = match_hook_in_calls(&parsed.calls, &want_key, hook_at, hint)
            {
                best_match = Some((score, rec.clone()));
            }
        }
        if kind == ProviderKind::Claude {
            for sub_path in claude_subagent_paths_for(&main_path, &task.session) {
                if let Ok(parsed) = parse_transcript_file(ProviderKind::Claude, &sub_path) {
                    if let Some((score, rec)) =
                        match_hook_in_calls(&parsed.calls, &want_key, hook_at, hint)
                    {
                        if best_match
                            .as_ref()
                            .is_none_or(|(best_score, _)| score < *best_score)
                        {
                            best_match = Some((score, rec.clone()));
                        }
                    }
                }
            }
        }
        if let Some((_, rec)) = best_match {
            let mut resp = format_tool_call_response(&rec);
            resp["call_id"] = json!(call_id);
            return Some(resp);
        }
    }

    // Fallback: redacted summary constructed directly from the hook event row.
    let mut input_map = serde_json::Map::new();
    if let Some(c) = command {
        input_map.insert("command".to_owned(), json!(c));
    }
    if let Some(f) = file {
        input_map.insert("file_path".to_owned(), json!(f));
    }
    if let Some(a) = about {
        if is_shell_tool(hook_tool) && !input_map.contains_key("command") {
            input_map.insert("command".to_owned(), json!(a));
        } else if classify_tool(hook_tool).0 == "file" && !input_map.contains_key("file_path") {
            input_map.insert("file_path".to_owned(), json!(a));
        } else {
            input_map.insert("about".to_owned(), json!(a));
        }
    }
    if let Some(d) = did {
        input_map.insert("description".to_owned(), json!(d));
    }
    let raw_input = if input_map.is_empty() {
        String::new()
    } else {
        serde_json::to_string_pretty(&Value::Object(input_map)).unwrap_or_default()
    };
    let (input_redacted, truncated) = clip_redacted(&raw_input, MAX_TOOL_TEXT_BYTES);
    Some(json!({
        "call_id": call_id,
        "name": redact_text(hook_tool),
        "input_redacted": input_redacted,
        "output_redacted": "",
        "structured_patch": Value::Null,
        "error": ev_name == "PostToolUseFailure",
        "duration_ms": Value::Null,
        "truncated": truncated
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
    let task = load_task_row(board, task_id)?;
    let live = is_live_state(&task.state);

    // 1. Search main task transcript first (rich structured_patch + raw input/output).
    if let Some((kind, main_path)) = locate_main_transcript(board, task_id) {
        if let Ok(parsed) = parse_transcript_file(kind, &main_path) {
            if let Some(rec) = parsed.calls.iter().find(|c| c.call_id == call_id) {
                return Ok(format_tool_call_response(rec));
            }
        }
        // 2. Search Claude subagent transcripts directly (preserves structuredPatch).
        if kind == ProviderKind::Claude {
            for sub_path in claude_subagent_paths_for(&main_path, &task.session) {
                if let Ok(parsed) = parse_transcript_file(ProviderKind::Claude, &sub_path) {
                    if let Some(rec) = parsed.calls.iter().find(|c| c.call_id == call_id) {
                        return Ok(format_tool_call_response(rec));
                    }
                }
            }
        }
    }

    // 3. Fallback: scan all subagents via `agents::list` + `agents::log` (Codex/Grok/Agy/CLI).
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
                "name": redact_text(&te.name),
                "input_redacted": input_redacted,
                "output_redacted": output_redacted,
                "structured_patch": Value::Null,
                "error": error,
                "duration_ms": duration_ms,
                "truncated": cut_in || cut_out
            }));
        }
    }

    // 4. Fallback for synthetic hook event call_ids (`ev-<id>` from live bus / `hook-<id>` from replay).
    if let Some(val) = resolve_hook_event_tool(board, &task, task_id, call_id) {
        return Ok(val);
    }

    bail!("not_found")
}

// ---------- 4. inspect.file_diff ----------

fn find_branch_merge_base(board: &Board, root: &Path) -> Option<String> {
    let head = uproc::git_opt(root, &["rev-parse", "HEAD"])?;
    // Prefer the main checkout's current branch, then origin/HEAD, then main/master.
    let mut candidates: Vec<String> = Vec::new();
    if let Some(b) = uproc::git_opt(&board.project, &["symbolic-ref", "--short", "HEAD"]) {
        candidates.push(b);
    }
    if let Some(sym) = uproc::git_opt(root, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
    {
        candidates.push(sym);
    }
    candidates.push("main".to_owned());
    candidates.push("master".to_owned());

    let cur_branch = uproc::git_opt(root, &["symbolic-ref", "--short", "HEAD"]);
    for cand in candidates {
        if cur_branch.as_deref() == Some(cand.as_str()) {
            continue;
        }
        if let Some(base) = uproc::git_opt(root, &["merge-base", &cand, &head]) {
            if base != head {
                return Some(base);
            }
        }
    }
    None
}

fn run_git_diff(root: &Path, args: &[&str]) -> Result<(String, bool)> {
    let mut cmd = uproc::git_cmd(root);
    cmd.args(args);
    let res = uproc::run_with_timeout(&mut cmd, None, Duration::from_secs(10), MAX_DIFF_BYTES + 1)?;
    if !res.success() {
        return Ok((String::new(), false));
    }
    Ok((
        String::from_utf8_lossy(&res.stdout).into_owned(),
        res.stdout_truncated,
    ))
}

fn synthesize_untracked_diff(target: &Path, rel: &str) -> Result<(Vec<String>, bool)> {
    let bytes = fsx::read_capped(target, MAX_DIFF_BYTES + 1)?;
    let mut truncated = bytes.len() > MAX_DIFF_BYTES;
    let slice = if truncated {
        &bytes[..MAX_DIFF_BYTES]
    } else {
        &bytes[..]
    };
    if slice.contains(&0) {
        return Ok((
            vec![
                "--- /dev/null".to_owned(),
                format!("+++ b/{rel}"),
                "Binary file (untracked)".to_owned(),
            ],
            false,
        ));
    }
    let content = String::from_utf8_lossy(slice);
    let lines: Vec<&str> = content.lines().collect();
    let mut hunks = vec![
        "--- /dev/null".to_owned(),
        format!("+++ b/{rel}"),
        format!("@@ -0,0 +1,{} @@", lines.len().max(1)),
    ];
    let mut used = hunks.iter().map(|s| s.len() + 1).sum::<usize>();
    for line in lines {
        let safe = format!("+{}", redact_text(text::strip_bom(line)));
        used = used.saturating_add(safe.len().saturating_add(1));
        if used > MAX_DIFF_BYTES {
            truncated = true;
            break;
        }
        hunks.push(safe);
    }
    Ok((hunks, truncated))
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

    let task = load_task_row(board, task_id)?;
    let root = task_root(board, task_id, task.isolated);
    let target = root.join(rel);
    ensure!(
        !upath::is_symlink_or_reparse(&target),
        "Refusing to diff symlink or reparse point"
    );
    ensure!(
        upath::path_inside(&target, &root),
        "Requested file path escapes the task workspace"
    );

    // 1. Try diffing from merge-base against working tree (covers committed branch edits +
    //    staged edits + unstaged edits in a single unified diff).
    let (mut raw, mut truncated) = if let Some(base) = find_branch_merge_base(board, &root) {
        run_git_diff(&root, &["diff", "--no-color", &base, "--", rel])?
    } else {
        (String::new(), false)
    };

    // 2. If empty (e.g. non-isolated or no diverged branch), diff HEAD vs working tree (staged + unstaged).
    if raw.trim().is_empty() {
        let (r2, t2) = run_git_diff(&root, &["diff", "--no-color", "HEAD", "--", rel])?;
        if !r2.trim().is_empty() {
            raw = r2;
            truncated |= t2;
        }
    }

    // 3. Fallback for unborn branches (no HEAD yet): try --cached then plain unstaged diff.
    if raw.trim().is_empty() {
        let (r3, t3) = run_git_diff(&root, &["diff", "--no-color", "--cached", "--", rel])?;
        if !r3.trim().is_empty() {
            raw = r3;
            truncated |= t3;
        } else {
            let (r4, t4) = run_git_diff(&root, &["diff", "--no-color", "--", rel])?;
            raw = r4;
            truncated |= t4;
        }
    }

    // 4. Untracked new file check.
    if raw.trim().is_empty() && target.is_file() {
        let untracked = uproc::git_opt(
            &root,
            &["ls-files", "--others", "--exclude-standard", "--", rel],
        );
        if untracked.is_some_and(|s| !s.is_empty()) {
            let (hunks, trunc) = synthesize_untracked_diff(&target, rel)?;
            return Ok(json!({
                "path": rel,
                "status": "added",
                "hunks": hunks,
                "truncated": trunc
            }));
        }
    }

    let mut status = "modified";
    let mut hunks = Vec::new();
    let mut bytes_used = 0usize;

    for line in raw.lines() {
        if line.starts_with("new file mode") {
            status = "added";
        } else if line.starts_with("deleted file mode") {
            status = "deleted";
        }
        let safe = redact_text(text::strip_bom(line));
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

// ---------- 5. inspect.file_history ----------

struct HistoryEdit {
    task_id: u32,
    agent_id: Option<String>,
    label: String,
    tool: Option<String>,
    at: Option<u64>,
    diff: Option<String>,
    seq: usize,
}

fn validate_history_target(
    raw: &str,
    outside_worktree: bool,
    root: &Path,
) -> Result<(String, PathBuf)> {
    let trimmed = raw.trim();
    ensure!(
        !trimmed.is_empty() && trimmed.len() <= 4096,
        "Invalid path for inspect.file_history"
    );
    ensure!(
        !trimmed.bytes().any(|b| b < 0x20 || b == 0x7f),
        "Path must not contain control characters"
    );
    if outside_worktree {
        let expanded = if let Some(rest) = trimmed
            .strip_prefix("~/")
            .or_else(|| trimmed.strip_prefix("~\\"))
        {
            upath::user_home()
                .context("Could not resolve user home")?
                .join(rest)
        } else {
            PathBuf::from(trimmed)
        };
        ensure!(
            !upath::is_unc_path(&expanded) && expanded.is_absolute(),
            "outside_worktree path must be a local absolute path or ~/..."
        );
        for comp in expanded.components() {
            if let Component::Normal(seg) = comp {
                ensure!(
                    !upath::is_windows_reserved_name(&seg.to_string_lossy()),
                    "Reserved device name not permitted"
                );
            }
        }
        let abs = upath::normalize_lexical(&upath::strip_verbatim(&expanded));
        return Ok((trimmed.to_owned(), abs));
    }
    ensure!(
        manifest::valid_rel_path(trimmed),
        "Path must be a safe relative path inside the workspace"
    );
    let abs = upath::normalize_lexical(&upath::strip_verbatim(&root.join(trimmed)));
    ensure!(
        upath::path_inside(&abs, root),
        "Requested path escapes the task workspace"
    );
    Ok((trimmed.to_owned(), abs))
}

fn edit_matches_target(
    candidate_abs: &Path,
    target_abs: &Path,
    root: &Path,
    target_rel: Option<&str>,
) -> bool {
    if upath::norm_key(candidate_abs) == upath::norm_key(target_abs) {
        return true;
    }
    if let Some(rel) = target_rel {
        let (disp, outside) = shell_paths::format_display_path(candidate_abs, Some(root));
        if !outside {
            return if cfg!(any(windows, target_os = "macos")) {
                disp.eq_ignore_ascii_case(rel)
            } else {
                disp == rel
            };
        }
    }
    false
}

struct HistoryTarget<'a> {
    task_id: u32,
    agent_id: Option<&'a str>,
    root: &'a Path,
    target_abs: &'a Path,
    target_rel: Option<&'a str>,
}

fn collect_edits_from_parsed(
    parsed: &ParsedTranscript,
    target: &HistoryTarget<'_>,
    seq: &mut usize,
    out: &mut Vec<HistoryEdit>,
) {
    let HistoryTarget {
        task_id,
        agent_id,
        root,
        target_abs,
        target_rel,
    } = *target;
    for c in &parsed.calls {
        if c.error {
            continue;
        }
        let key = tool_key(&c.name);
        let call_cwd = c
            .cwd
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && !upath::is_unc_path(p));
        let eff_cwd = call_cwd.as_deref().unwrap_or(root);

        // 1. Native file write/edit/patch tools
        if matches!(
            key.as_str(),
            "edit"
                | "multiedit"
                | "write"
                | "notebookedit"
                | "writefile"
                | "writetofile"
                | "editfile"
                | "replace"
                | "replacefilecontent"
                | "multireplacefilecontent"
                | "applypatch"
                | "filechange"
        ) {
            let touches = shell_paths::extract_arg_touches_in(
                &c.name,
                &c.input,
                Some(eff_cwd),
                Some(root),
                None,
            );
            let matched = touches.iter().any(|t| {
                t.kind == "file"
                    && t.op == "write"
                    && t.abs_path.as_deref().is_some_and(|p| {
                        edit_matches_target(Path::new(p), target_abs, root, target_rel)
                    })
            });
            if matched {
                let label = match key.as_str() {
                    "write" | "writefile" | "writetofile" => "Written",
                    _ => "Edited",
                };
                let diff = c
                    .structured_patch
                    .as_deref()
                    .or_else(|| {
                        if matches!(key.as_str(), "applypatch" | "filechange") {
                            c.input.as_str()
                        } else {
                            None
                        }
                    })
                    .map(|d| clip_redacted(d, MAX_EDIT_DIFF_BYTES).0);
                *seq += 1;
                out.push(HistoryEdit {
                    task_id,
                    agent_id: agent_id.map(str::to_owned),
                    label: label.to_owned(),
                    tool: Some(redact_text(&c.name)),
                    at: c.ended_at.or(c.started_at),
                    diff,
                    seq: *seq,
                });
            }
            continue;
        }

        // 2. Shell command edits detected via `shell_paths`
        if is_shell_tool(&c.name) {
            let cmd = match &c.input {
                Value::String(_) | Value::Array(_) => {
                    shell_paths::command_line_from_value(&c.input)
                }
                Value::Object(_) => ["command", "CommandLine", "cmd"]
                    .iter()
                    .find_map(|k| c.input.get(*k).and_then(shell_paths::command_line_from_value)),
                _ => None,
            };
            let Some(line) = cmd else { continue };
            let shell_flavour = match key.as_str() {
                "bash" => Some("posix"),
                "powershell" => Some("powershell"),
                _ => None,
            };
            let touches = shell_paths::extract_shell_touches_in(
                &line,
                Some(eff_cwd),
                Some(root),
                shell_flavour,
            );
            let matched = touches.iter().any(|t| {
                t.kind == "file"
                    && t.op == "write"
                    && t.abs_path.as_deref().is_some_and(|p| {
                        edit_matches_target(Path::new(p), target_abs, root, target_rel)
                    })
            });
            if matched {
                let (safe_cmd, _) = clip_redacted(&line, MAX_EDIT_DIFF_BYTES);
                *seq += 1;
                out.push(HistoryEdit {
                    task_id,
                    agent_id: agent_id.map(str::to_owned),
                    label: "Changed by a command".to_owned(),
                    tool: Some(redact_text(&c.name)),
                    at: c.ended_at.or(c.started_at),
                    diff: Some(safe_cmd),
                    seq: *seq,
                });
            }
        }
    }
}

pub(crate) fn file_history(board: &Board, params: &Value) -> Result<Value> {
    let raw_path = params
        .get("path")
        .and_then(Value::as_str)
        .context("inspect.file_history requires path")?;
    let outside_worktree = params
        .get("outside_worktree")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_HISTORY_LIMIT, |n| {
            (n as usize).clamp(1, MAX_HISTORY_EDITS)
        });

    let task_ids: Vec<u32> = match params.get("task_id").and_then(Value::as_u64) {
        Some(n) => vec![u32::try_from(n).context("Invalid task_id")?],
        None => {
            let mut stmt = board
                .conn()
                .prepare("SELECT id FROM tasks ORDER BY updated DESC, id DESC LIMIT ?1")?;
            let ids: Vec<u32> = stmt
                .query_map([MAX_HISTORY_TASKS as i64], |r| r.get::<_, u32>(0))?
                .filter_map(std::result::Result::ok)
                .collect();
            ids
        }
    };

    let (reported_path, _) =
        validate_history_target(raw_path, outside_worktree, &board.project)?;
    let target_rel = (!outside_worktree).then_some(reported_path.as_str());

    let mut edits: Vec<HistoryEdit> = Vec::new();
    let mut seq = 0usize;

    for tid in task_ids {
        let Ok(task) = load_task_row(board, tid) else {
            continue;
        };
        let root = task_root(board, tid, task.isolated);
        let Ok((_, target_abs)) = validate_history_target(raw_path, outside_worktree, &root) else {
            continue;
        };

        if let Some((kind, main_path)) = locate_main_transcript(board, tid) {
            if let Ok(parsed) = parse_transcript_file(kind, &main_path) {
                let target = HistoryTarget {
                    task_id: tid,
                    agent_id: None,
                    root: &root,
                    target_abs: &target_abs,
                    target_rel,
                };
                collect_edits_from_parsed(&parsed, &target, &mut seq, &mut edits);
            }
            if kind == ProviderKind::Claude {
                for sub_path in claude_subagent_paths_for(&main_path, &task.session) {
                    let sub_id = sub_path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("subagent");
                    if let Ok(parsed) = parse_transcript_file(ProviderKind::Claude, &sub_path) {
                        let target = HistoryTarget {
                            task_id: tid,
                            agent_id: Some(sub_id),
                            root: &root,
                            target_abs: &target_abs,
                            target_rel,
                        };
                        collect_edits_from_parsed(&parsed, &target, &mut seq, &mut edits);
                    }
                }
            }
        }
    }

    // Newest-first chronological sort (breaking ties by reverse encounter order).
    edits.sort_by(|a, b| {
        b.at.unwrap_or(0)
            .cmp(&a.at.unwrap_or(0))
            .then_with(|| b.seq.cmp(&a.seq))
    });

    let truncated = edits.len() > limit;
    edits.truncate(limit);

    let rows: Vec<Value> = edits
        .into_iter()
        .map(|e| {
            json!({
                "task_id": e.task_id,
                "agent_id": e.agent_id,
                "label": e.label,
                "tool": e.tool,
                "at": e.at,
                "diff": e.diff
            })
        })
        .collect();

    Ok(json!({
        "path": reported_path,
        "edits": rows,
        "truncated": truncated
    }))
}

// ---------- 6. inspect.activity_replay ----------

fn context_cue(percent: u64) -> &'static str {
    if percent >= 85 {
        "hot"
    } else if percent >= 65 {
        "warm"
    } else {
        "normal"
    }
}

fn known_context_window(model: Option<&str>) -> Option<u64> {
    let m = model?.to_ascii_lowercase();
    if m.contains("claude") || m.contains("opus") || m.contains("sonnet") || m.contains("haiku") {
        return Some(200_000);
    }
    if m.contains("gemini") {
        return Some(1_000_000);
    }
    if m.contains("grok") {
        return Some(256_000);
    }
    if m.contains("gpt-") || m.contains("codex") || m.contains("o3") || m.contains("o4") {
        return Some(200_000);
    }
    None
}

pub(crate) fn activity_replay(board: &Board, params: &Value) -> Result<Value> {
    let task_id = u32::try_from(
        params
            .get("task_id")
            .and_then(Value::as_u64)
            .context("inspect.activity_replay requires task_id")?,
    )
    .context("Invalid task_id")?;
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_REPLAY_LIMIT, |n| {
            (n as usize).clamp(1, MAX_REPLAY_RECORDS)
        });
    let board_id = params
        .get("board_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| board.pref("board").ok().flatten())
        .unwrap_or_default();

    let task = load_task_row(board, task_id)?;
    let live = is_live_state(&task.state);
    let root = task_root(board, task_id, task.isolated);

    // Collect (timestamp, sequence_tiebreaker, record) for chronological sort.
    let mut timeline: Vec<(u64, usize, Value)> = Vec::new();
    let mut seq = 0usize;
    let mut push = |at: Option<u64>, rec: Value| {
        seq += 1;
        timeline.push((at.unwrap_or(0), seq, rec));
    };

    let main_started = task
        .began
        .or(Some(task.created))
        .and_then(|v| u64::try_from(v).ok());
    let main_updated = u64::try_from(task.updated).ok();
    let main_agent_state = match task.state.as_str() {
        "done" | "review" => "completed",
        "failed" => "failed",
        "running" | "starting" => "running",
        _ => "quiet",
    };

    // 1. Main task agent record
    push(
        main_started,
        json!({
            "type": "agent",
            "board_id": board_id,
            "task_id": task_id,
            "id": format!("task:{task_id}"),
            "parent": Value::Null,
            "provider": task.provider,
            "role": "main",
            "title": task.title,
            "model": (!task.model.is_empty()).then_some(task.model.as_str()),
            "effort": (!task.effort.is_empty()).then_some(task.effort.as_str()),
            "state": main_agent_state,
            "doing": "",
            "steps": Value::Null,
            "started": main_started,
            "updated": main_updated,
            "ended": (!live).then_some(main_updated).flatten(),
            "cli": false,
            "depth": 0
        }),
    );

    // 2. Subagents from `agents::list`
    for sub in agents::list(board, task_id, live) {
        let mut rec = sub;
        if let Some(m) = rec.as_object_mut() {
            m.insert("type".to_owned(), json!("agent"));
            m.insert("board_id".to_owned(), json!(board_id));
            m.insert("task_id".to_owned(), json!(task_id));
        }
        let at = rec
            .get("started")
            .or_else(|| rec.get("updated"))
            .and_then(Value::as_u64);
        push(at, rec);
    }

    // 3. Reconstruct calls, resources, instruction files, and context from main transcript
    let mut has_transcript_calls = false;
    if let Some((kind, main_path)) = locate_main_transcript(board, task_id) {
        for instr in shell_paths::extract_instruction_files(&main_path) {
            let (disp, outside) = shell_paths::format_display_path(Path::new(&instr), Some(&root));
            push(
                main_started,
                json!({
                    "type": "resource",
                    "board_id": board_id,
                    "task_id": task_id,
                    "agent_id": Value::Null,
                    "call_id": Value::Null,
                    "kind": "instruction",
                    "op": "read",
                    "path": disp,
                    "url": Value::Null,
                    "outside": outside,
                    "server": Value::Null,
                    "at": main_started
                }),
            );
        }

        if let Ok(parsed) = parse_transcript_file(kind, &main_path) {
            has_transcript_calls = !parsed.calls.is_empty();
            for (call_idx, c) in parsed.calls.iter().enumerate() {
                let (class, mcp_server, mcp_tool) = classify_tool(&c.name);
                let safe_tool = redact_text(&c.name);
                let cid = if c.call_id.is_empty() {
                    format!("call-{call_idx}")
                } else {
                    c.call_id.clone()
                };
                push(
                    c.started_at,
                    json!({
                        "type": "call",
                        "board_id": board_id,
                        "task_id": task_id,
                        "agent_id": Value::Null,
                        "call_id": cid,
                        "tool": safe_tool,
                        "class": class,
                        "mcp_server": mcp_server,
                        "mcp_tool": mcp_tool,
                        "state": "start",
                        "ok": true,
                        "error": Value::Null,
                        "duration_ms": Value::Null,
                        "by_subagent": false,
                        "at": c.started_at
                    }),
                );

                let call_cwd = c
                    .cwd
                    .as_deref()
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute() && !upath::is_unc_path(p));
                let touches = shell_paths::extract_arg_touches_in(
                    &c.name,
                    &c.input,
                    Some(call_cwd.as_deref().unwrap_or(&root)),
                    Some(&root),
                    mcp_server.as_deref(),
                );
                for t in touches {
                    let (path_v, url_v) = if t.kind == "url" {
                        (Value::Null, json!(t.target))
                    } else {
                        (json!(t.target), Value::Null)
                    };
                    push(
                        c.started_at,
                        json!({
                            "type": "resource",
                            "board_id": board_id,
                            "task_id": task_id,
                            "agent_id": Value::Null,
                            "call_id": cid,
                            "kind": t.kind,
                            "op": t.op,
                            "path": path_v,
                            "url": url_v,
                            "outside": t.outside_workspace,
                            "server": t.server,
                            "at": c.started_at
                        }),
                    );
                }

                if c.ended_at.is_some() || c.output.is_some() || c.error {
                    let dur = match (c.started_at, c.ended_at) {
                        (Some(a), Some(b)) if b >= a => {
                            Some(b.saturating_sub(a).saturating_mul(1_000))
                        }
                        _ => None,
                    };
                    push(
                        c.ended_at.or(c.started_at),
                        json!({
                            "type": "call",
                            "board_id": board_id,
                            "task_id": task_id,
                            "agent_id": Value::Null,
                            "call_id": cid,
                            "tool": safe_tool,
                            "class": class,
                            "mcp_server": mcp_server,
                            "mcp_tool": mcp_tool,
                            "state": "end",
                            "ok": !c.error,
                            "error": c.error.then_some("tool_error"),
                            "duration_ms": dur,
                            "by_subagent": false,
                            "at": c.ended_at.or(c.started_at)
                        }),
                    );
                }
            }

            for ctx in &parsed.contexts {
                let lim = ctx
                    .limit_tokens
                    .or_else(|| known_context_window(ctx.model.as_deref()));
                let pct = lim
                    .filter(|&l| l > 0)
                    .map(|l| (ctx.used_tokens.saturating_mul(100) / l).min(100))
                    .unwrap_or(0);
                push(
                    ctx.at,
                    json!({
                        "type": "context",
                        "board_id": board_id,
                        "task_id": task_id,
                        "agent_id": format!("task:{task_id}"),
                        "used_tokens": ctx.used_tokens,
                        "limit_tokens": lim,
                        "percent": pct,
                        "cue": context_cue(pct),
                        "handoff_suggested": pct >= 85,
                        "model": ctx.model,
                        "effort": ctx.effort,
                        "at": ctx.at
                    }),
                );
            }
        }
    }

    // 4. Supplement/fallback from board `events` table when transcript has no tool calls
    if !has_transcript_calls {
        let mut seen_files: HashSet<String> = HashSet::new();
        if let Ok(mut stmt) = board.conn().prepare(
            "SELECT id, at, kind, data FROM events WHERE task=?1 AND kind='hook' ORDER BY id ASC LIMIT 500",
        ) {
            if let Ok(rows) = stmt.query_map([task_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            }) {
                for (eid, at_i, _, data) in rows.flatten() {
                    let Ok(v) = serde_json::from_str::<Value>(&data) else {
                        continue;
                    };
                    let at = u64::try_from(at_i).ok();
                    let ev_name = v.get("event").and_then(Value::as_str).unwrap_or("");
                    if let Some(tool_name) = v.get("tool").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        let (class, mcp_server, mcp_tool) = classify_tool(tool_name);
                        let phase = if matches!(ev_name, "PostToolUse" | "PostToolUseFailure") {
                            "end"
                        } else {
                            "start"
                        };
                        let ok = ev_name != "PostToolUseFailure";
                        let cid = format!("hook-{eid}");
                        push(
                            at,
                            json!({
                                "type": "call",
                                "board_id": board_id,
                                "task_id": task_id,
                                "agent_id": Value::Null,
                                "call_id": cid,
                                "tool": redact_text(tool_name),
                                "class": class,
                                "mcp_server": mcp_server,
                                "mcp_tool": mcp_tool,
                                "state": phase,
                                "ok": ok,
                                "error": (!ok).then_some("tool_error"),
                                "duration_ms": Value::Null,
                                "by_subagent": false,
                                "at": at
                            }),
                        );
                        if let Some(f) = v.get("file").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            let safe_f = redact_text(f);
                            if seen_files.insert(format!("{eid}:{safe_f}")) {
                                push(
                                    at,
                                    json!({
                                        "type": "resource",
                                        "board_id": board_id,
                                        "task_id": task_id,
                                        "agent_id": Value::Null,
                                        "call_id": cid,
                                        "kind": "file",
                                        "op": "write",
                                        "path": safe_f,
                                        "url": Value::Null,
                                        "outside": false,
                                        "server": Value::Null,
                                        "at": at
                                    }),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    timeline.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let truncated = timeline.len() > limit;
    if truncated {
        timeline.truncate(limit);
    }
    let records: Vec<Value> = timeline.into_iter().map(|(_, _, r)| r).collect();

    Ok(json!({
        "board_id": board_id,
        "task_id": task_id,
        "provider": task.provider,
        "title": task.title,
        "state": task.state,
        "records": records,
        "truncated": truncated
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home;
    use std::fs;

    fn write_claude_fixture(transcript: &Path, root: &Path) -> Result<()> {
        let src_file = root.join("src/app.rs");
        let fake_tok = format!("sk-{}{}", "1234567890", "abcdef1234");
        let cmd_line = format!("echo '// touched' >> src/app.rs && echo OPENAI_API_KEY={fake_tok}");
        let out_line = format!("OPENAI_API_KEY={fake_tok}\nall tests passed");
        let lines = vec![
            json!({
                "type": "attachment",
                "timestamp": "2026-12-30T10:00:00Z",
                "attachment": {
                    "type": "instructions",
                    "files": [{ "path": root.join("CLAUDE.md").to_string_lossy() }]
                }
            }),
            json!({
                "type": "user",
                "timestamp": "2026-12-30T10:00:01Z",
                "cwd": root.to_string_lossy(),
                "message": { "role": "user", "content": "Update app.rs and run tests" }
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-12-30T10:00:02Z",
                "cwd": root.to_string_lossy(),
                "message": {
                    "role": "assistant",
                    "model": "claude-opus-4-6",
                    "usage": { "input_tokens": 12000, "cache_read_input_tokens": 3000, "output_tokens": 500 },
                    "content": [
                        { "type": "thinking", "thinking": "Plan the edit carefully" },
                        { "type": "thinking", "thinking": "" },
                        { "type": "redacted_thinking", "data": "opaque" },
                        {
                            "type": "tool_use",
                            "id": "call_edit_1",
                            "name": "Edit",
                            "input": {
                                "file_path": src_file.to_string_lossy(),
                                "old_string": "fn old() {}",
                                "new_string": "fn updated() {}"
                            }
                        }
                    ]
                }
            }),
            json!({
                "type": "user",
                "timestamp": "2026-12-30T10:00:04Z",
                "cwd": root.to_string_lossy(),
                "toolUseResult": {
                    "filePath": src_file.to_string_lossy(),
                    "structuredPatch": [{
                        "oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1,
                        "lines": ["-fn old() {}", "+fn updated() {}"]
                    }]
                },
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "call_edit_1",
                        "content": "File updated",
                        "is_error": false
                    }]
                }
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-12-30T10:00:05Z",
                "cwd": root.to_string_lossy(),
                "message": {
                    "role": "assistant",
                    "model": "claude-opus-4-6",
                    "content": [{
                        "type": "tool_use",
                        "id": "call_sh_1",
                        "name": "Bash",
                        "input": { "command": cmd_line }
                    }]
                }
            }),
            json!({
                "type": "user",
                "timestamp": "2026-12-30T10:00:07Z",
                "cwd": root.to_string_lossy(),
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "call_sh_1",
                        "content": out_line,
                        "is_error": false
                    }]
                }
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-12-30T10:00:08Z",
                "cwd": root.to_string_lossy(),
                "message": {
                    "role": "assistant",
                    "model": "claude-opus-4-6",
                    "stop_reason": "end_turn",
                    "content": [{ "type": "text", "text": "Done updating src/app.rs." }]
                }
            }),
        ];
        let mut raw = String::new();
        for l in lines {
            raw.push_str(&serde_json::to_string(&l)?);
            raw.push('\n');
        }
        fs::write(transcript, raw)?;
        Ok(())
    }

    #[test]
    fn inspect_conversation_terminal_tool_history_and_replay_cover_main_transcript() -> Result<()> {
        let _guard = crate::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_home = std::env::var_os("ENTOMATICA_HOME");
        let prev_task = std::env::var_os("ENTOMATICA_TASK");
        let tmp_home = tempfile::tempdir()?;
        let tmp_proj = tempfile::tempdir()?;
        let home_dir = tmp_home.path().canonicalize()?;
        let proj_dir = tmp_proj.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home_dir);
        std::env::remove_var("ENTOMATICA_TASK");

        let res = (|| -> Result<()> {
            fs::create_dir_all(proj_dir.join("src"))?;
            fs::write(proj_dir.join("src/app.rs"), "fn updated() {}\n")?;
            fs::write(proj_dir.join("CLAUDE.md"), "# rules\n")?;

            Board::init(&proj_dir, 2)?;
            let board = Board::open(&proj_dir)?;
            home::trust(&board)?;
            let board_id = board.pref("board")?.unwrap();
            board.conn().execute(
                "INSERT INTO tasks(title, prompt, state, provider, model, session, attempt, isolated, place, attention, line, created, began, updated, needs, reports) \
                 VALUES ('Update app', 'Update app.rs', 'done', 'claude', 'claude-opus-4-6', 'sess-main', 1, 0, 'panel', '', '', 1798624800, 1798624800, 1798624808, '', 1)",
                [],
            )?;
            let task_id = 1u32;
            let transcript_path = tmp_home.path().join("main-transcript.jsonl");
            write_claude_fixture(&transcript_path, &proj_dir)?;
            board.set_fact(
                task_id,
                "transcript.path",
                &transcript_path.to_string_lossy(),
            )?;

            // 1. inspect.conversation (main session + thoughts + unrecorded thoughts + backward pagination)
            let conv_back = conversation(
                &board,
                &json!({ "board_id": board_id, "task_id": task_id, "direction": "backward", "limit": 2 }),
            )?;
            assert_eq!(conv_back["direction"], "backward");
            assert_eq!(conv_back["entries"].as_array().unwrap().len(), 2);
            assert_eq!(conv_back["more"], true);
            assert_eq!(conv_back["recorded_thoughts"], 1);
            assert_eq!(conv_back["unrecorded_thoughts"], 2);
            assert_eq!(
                conv_back["thoughts"][0]["text"],
                "Plan the edit carefully"
            );
            let next_cur = conv_back["next"].as_str().unwrap().to_owned();
            let conv_earlier = conversation(
                &board,
                &json!({ "board_id": board_id, "task_id": task_id, "direction": "backward", "cursor": next_cur, "limit": 2 }),
            )?;
            assert_eq!(conv_earlier["entries"].as_array().unwrap().len(), 2);

            // 2. inspect.terminal extracts redacted shell command + output from transcript
            let term = terminal(&board, &json!({ "board_id": board_id, "task_id": task_id }))?;
            assert_eq!(term["source"], "transcript");
            let cmds = term["commands"].as_array().unwrap();
            assert_eq!(cmds.len(), 1);
            assert_eq!(cmds[0]["call_id"], "call_sh_1");
            assert!(!cmds[0]["command"].as_str().unwrap().contains("sk-1234567890"));
            assert!(cmds[0]["output"].as_str().unwrap().contains("[redacted]"));
            assert!(cmds[0]["output"].as_str().unwrap().contains("all tests passed"));

            // 3. inspect.tool finds main session tool call + structured_patch + duration_ms
            let tl = tool(
                &board,
                &json!({ "board_id": board_id, "task_id": task_id, "call_id": "call_edit_1" }),
            )?;
            assert_eq!(tl["name"], "Edit");
            assert_eq!(tl["duration_ms"], 2000);
            assert!(tl["structured_patch"]
                .as_str()
                .unwrap()
                .contains("+fn updated() {}"));

            // 4. inspect.file_history finds BOTH Edit AND Bash redirect edit newest-first
            let hist = file_history(
                &board,
                &json!({ "board_id": board_id, "task_id": task_id, "path": "src/app.rs" }),
            )?;
            let edits = hist["edits"].as_array().unwrap();
            assert_eq!(edits.len(), 2);
            assert_eq!(edits[0]["label"], "Changed by a command");
            assert_eq!(edits[1]["label"], "Edited");
            assert!(edits[1]["diff"].as_str().unwrap().contains("+fn updated() {}"));

            // 5. inspect.activity_replay emits agent + call + resource + instruction + context
            let replay = activity_replay(
                &board,
                &json!({ "board_id": board_id, "task_id": task_id }),
            )?;
            let recs = replay["records"].as_array().unwrap();
            assert!(recs.iter().any(|r| r["type"] == "agent"));
            assert!(recs
                .iter()
                .any(|r| r["type"] == "call" && r["tool"] == "Edit" && r["state"] == "end"));
            assert!(recs
                .iter()
                .any(|r| r["type"] == "resource" && r["kind"] == "file" && r["path"] == "src/app.rs"));
            assert!(recs
                .iter()
                .any(|r| r["type"] == "resource" && r["kind"] == "instruction" && r["path"] == "CLAUDE.md"));
            assert!(recs
                .iter()
                .any(|r| r["type"] == "context" && r["used_tokens"] == 15500));

            Ok(())
        })();

        match prev_home {
            Some(v) => std::env::set_var("ENTOMATICA_HOME", v),
            None => std::env::remove_var("ENTOMATICA_HOME"),
        }
        match prev_task {
            Some(v) => std::env::set_var("ENTOMATICA_TASK", v),
            None => std::env::remove_var("ENTOMATICA_TASK"),
        }
        res
    }

    #[test]
    fn inspect_file_diff_covers_committed_branch_staged_unstaged_and_untracked() -> Result<()> {
        let _guard = crate::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_home = std::env::var_os("ENTOMATICA_HOME");
        let prev_task = std::env::var_os("ENTOMATICA_TASK");
        let tmp_home = tempfile::tempdir()?;
        let tmp_proj = tempfile::tempdir()?;
        let home_dir = tmp_home.path().canonicalize()?;
        let proj_dir = tmp_proj.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home_dir);
        std::env::remove_var("ENTOMATICA_TASK");

        let res = (|| -> Result<()> {
            // Initialize git repo on main with one committed file.
            assert!(uproc::git_ok(&proj_dir, &["init", "-b", "main"]));
            assert!(uproc::git_ok(&proj_dir, &["config", "user.email", "test@example.invalid"]));
            assert!(uproc::git_ok(&proj_dir, &["config", "user.name", "Test User"]));
            fs::write(proj_dir.join("tracked.txt"), "line1\n")?;
            assert!(uproc::git_ok(&proj_dir, &["add", "tracked.txt"]));
            assert!(uproc::git_ok(&proj_dir, &["commit", "-m", "initial"]));

            // Create a feature branch with a committed change AND an untracked file.
            assert!(uproc::git_ok(&proj_dir, &["checkout", "-b", "feature"]));
            fs::write(proj_dir.join("tracked.txt"), "line1\ncommitted_line2\n")?;
            assert!(uproc::git_ok(&proj_dir, &["add", "tracked.txt"]));
            assert!(uproc::git_ok(&proj_dir, &["commit", "-m", "feature edit"]));
            fs::write(proj_dir.join("brand_new.txt"), "hello untracked\n")?;

            Board::init(&proj_dir, 2)?;
            let board = Board::open(&proj_dir)?;
            home::trust(&board)?;
            let board_id = board.pref("board")?.unwrap();
            board.conn().execute(
                "INSERT INTO tasks(title, prompt, state, provider, model, attempt, isolated, place, attention, line, created, updated, needs, reports) \
                 VALUES ('Diff test', 'Diff', 'review', 'claude', 'opus', 1, 0, 'panel', '', '', unixepoch(), unixepoch(), '', 0)",
                [],
            )?;
            let task_id = 1u32;

            // Committed branch change vs main must appear even though working tree is clean!
            let d_committed = file_diff(
                &board,
                &json!({ "board_id": board_id, "task_id": task_id, "path": "tracked.txt" }),
            )?;
            let hunks_str = d_committed["hunks"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(hunks_str.contains("+committed_line2"), "got: {hunks_str}");

            // Untracked new file must appear with status == "added"!
            let d_untracked = file_diff(
                &board,
                &json!({ "board_id": board_id, "task_id": task_id, "path": "brand_new.txt" }),
            )?;
            assert_eq!(d_untracked["status"], "added");
            let new_str = d_untracked["hunks"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(new_str.contains("+hello untracked"), "got: {new_str}");

            // Path traversal must be rejected!
            assert!(file_diff(
                &board,
                &json!({ "board_id": board_id, "task_id": task_id, "path": "../escape.txt" }),
            )
            .is_err());

            Ok(())
        })();

        match prev_home {
            Some(v) => std::env::set_var("ENTOMATICA_HOME", v),
            None => std::env::remove_var("ENTOMATICA_HOME"),
        }
        match prev_task {
            Some(v) => std::env::set_var("ENTOMATICA_TASK", v),
            None => std::env::remove_var("ENTOMATICA_TASK"),
        }
        res
    }

    #[test]
    fn inspect_handles_subagent_history_board_wide_history_codex_thoughts_and_fallbacks() -> Result<()> {
        let _guard = crate::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_home = std::env::var_os("ENTOMATICA_HOME");
        let prev_task = std::env::var_os("ENTOMATICA_TASK");
        let tmp_home = tempfile::tempdir()?;
        let tmp_proj = tempfile::tempdir()?;
        let home_dir = tmp_home.path().canonicalize()?;
        let proj_dir = tmp_proj.path().canonicalize()?;
        std::env::set_var("ENTOMATICA_HOME", &home_dir);
        std::env::remove_var("ENTOMATICA_TASK");

        let res = (|| -> Result<()> {
            fs::create_dir_all(proj_dir.join("src"))?;
            let shared_file = proj_dir.join("src/shared.rs");
            fs::write(&shared_file, "pub const V: u32 = 2;\n")?;

            Board::init(&proj_dir, 2)?;
            let board = Board::open(&proj_dir)?;
            home::trust(&board)?;
            let board_id = board.pref("board")?.unwrap();

            // Task #1: Claude with a subagent editing src/shared.rs
            board.conn().execute(
                "INSERT INTO tasks(title, prompt, state, provider, model, session, attempt, isolated, place, attention, line, created, began, updated, needs, reports) \
                 VALUES ('Claude with subagent', 'Work', 'done', 'claude', 'opus', 'sess-sub', 1, 0, 'panel', '', '', 1798624000, 1798624000, 1798624100, '', 1)",
                [],
            )?;
            let claude_main = home_dir.join("sess-sub.jsonl");
            fs::write(&claude_main, "")?;
            let sub_dir = home_dir.join("sess-sub").join("subagents");
            fs::create_dir_all(&sub_dir)?;
            let sub_file = sub_dir.join("agent-sub1.jsonl");
            let sub_lines = [
                json!({
                    "type": "assistant",
                    "timestamp": "2026-12-30T10:01:00Z",
                    "cwd": proj_dir.to_string_lossy(),
                    "message": {
                        "role": "assistant",
                        "content": [{
                            "type": "tool_use",
                            "id": "sub_call_1",
                            "name": "Edit",
                            "input": {
                                "file_path": shared_file.to_string_lossy(),
                                "old_string": "V: u32 = 1",
                                "new_string": "V: u32 = 2"
                            }
                        }]
                    }
                }),
                json!({
                    "type": "user",
                    "timestamp": "2026-12-30T10:01:02Z",
                    "cwd": proj_dir.to_string_lossy(),
                    "message": {
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": "sub_call_1",
                            "content": "ok",
                            "is_error": false
                        }]
                    }
                }),
            ];
            fs::write(
                &sub_file,
                sub_lines
                    .iter()
                    .map(|v| serde_json::to_string(v).unwrap())
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n",
            )?;
            board.set_fact(1, "transcript.path", &claude_main.to_string_lossy())?;

            // Task #2: Codex with recorded + unrecorded reasoning and apply_patch edit on src/shared.rs
            board.conn().execute(
                "INSERT INTO tasks(title, prompt, state, provider, model, session, attempt, isolated, place, attention, line, created, began, updated, needs, reports) \
                 VALUES ('Codex rollout', 'Work', 'done', 'codex', 'gpt-5-codex', 'thread-2', 1, 0, 'terminal', '', '', 1798624200, 1798624200, 1798624300, '', 1)",
                [],
            )?;
            let codex_file = home_dir.join("codex-2.jsonl");
            let codex_lines = [
                json!({ "type": "turn_context", "timestamp": "2026-12-30T10:05:00Z", "payload": { "model": "gpt-5-codex", "effort": "high", "cwd": proj_dir.to_string_lossy() } }),
                json!({ "type": "response_item", "timestamp": "2026-12-30T10:05:01Z", "payload": { "type": "reasoning", "summary": [] } }),
                json!({ "type": "response_item", "timestamp": "2026-12-30T10:05:02Z", "payload": { "type": "reasoning", "summary": [{ "type": "text", "text": "Checking shared.rs" }] } }),
                json!({ "type": "response_item", "timestamp": "2026-12-30T10:05:03Z", "payload": { "type": "custom_tool_call", "name": "apply_patch", "call_id": "cx_1", "input": "*** Begin Patch\n*** Update File: src/shared.rs\n@@\n-pub const V: u32 = 2;\n+pub const V: u32 = 3;\n*** End Patch" } }),
                json!({ "type": "response_item", "timestamp": "2026-12-30T10:05:04Z", "payload": { "type": "custom_tool_call_output", "call_id": "cx_1", "output": "Success. Updated the following files:\nM src/shared.rs" } }),
            ];
            fs::write(
                &codex_file,
                codex_lines
                    .iter()
                    .map(|v| serde_json::to_string(v).unwrap())
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n",
            )?;
            board.set_fact(2, "transcript.path", &codex_file.to_string_lossy())?;

            // Task #3: No transcript at all — tests DB turns & hook events fallback + process log fallback
            board.conn().execute(
                "INSERT INTO tasks(title, prompt, state, provider, model, attempt, isolated, place, attention, line, created, began, updated, needs, reports) \
                 VALUES ('Fallback task', 'Ask', 'done', 'claude', 'sonnet', 1, 0, 'terminal', '', '', 1798624400, 1798624400, 1798624500, '', 1)",
                [],
            )?;
            board.conn().execute(
                "INSERT INTO turns(task, attempt, at, prompt, reply, replied) VALUES (3, 1, 1798624401, 'Hello?', 'World!', 1798624405)",
                [],
            )?;
            board.record(
                3,
                "hook",
                &json!({ "event": "PostToolUse", "tool": "Edit", "file": "src/shared.rs" }).to_string(),
            )?;

            // Subagent tool inspection works via main->subagent scan
            let sub_tool = tool(
                &board,
                &json!({ "board_id": board_id, "task_id": 1, "call_id": "sub_call_1" }),
            )?;
            assert_eq!(sub_tool["name"], "Edit");
            assert!(sub_tool["structured_patch"].as_str().unwrap().contains("+V: u32 = 2"));

            // Codex thoughts count recorded=1, unrecorded=1
            let cx_conv = conversation(
                &board,
                &json!({ "board_id": board_id, "task_id": 2 }),
            )?;
            assert_eq!(cx_conv["recorded_thoughts"], 1);
            assert_eq!(cx_conv["unrecorded_thoughts"], 1);

            // Board-wide file_history (task_id omitted) finds edits from BOTH task #2 (Codex) and task #1's subagent!
            let all_hist = file_history(
                &board,
                &json!({ "board_id": board_id, "path": "src/shared.rs" }),
            )?;
            let edits = all_hist["edits"].as_array().unwrap();
            assert_eq!(edits.len(), 2);
            assert_eq!(edits[0]["task_id"], 2);
            assert_eq!(edits[1]["task_id"], 1);
            assert_eq!(edits[1]["agent_id"], "agent-sub1");

            // Fallback task #3 conversation reads board turns and activity_replay reads hook events
            let fb_conv = conversation(&board, &json!({ "board_id": board_id, "task_id": 3 }))?;
            assert_eq!(fb_conv["entries"].as_array().unwrap().len(), 2);
            let fb_rep = activity_replay(&board, &json!({ "board_id": board_id, "task_id": 3 }))?;
            let fb_recs = fb_rep["records"].as_array().unwrap();
            assert!(fb_recs.iter().any(|r| r["type"] == "call" && r["tool"] == "Edit"));
            assert!(fb_recs.iter().any(|r| r["type"] == "resource" && r["path"] == "src/shared.rs"));

            // Synthetic `ev-<id>` / `hook-<id>` call_id resolves via DB hook row fallback
            let hook_call_id = fb_recs
                .iter()
                .find(|r| r["type"] == "call")
                .and_then(|r| r["call_id"].as_str())
                .unwrap()
                .to_owned();
            let fb_tool = tool(
                &board,
                &json!({ "board_id": board_id, "task_id": 3, "call_id": hook_call_id }),
            )?;
            assert_eq!(fb_tool["call_id"], hook_call_id);
            assert_eq!(fb_tool["name"], "Edit");
            assert!(fb_tool["input_redacted"].as_str().unwrap().contains("src/shared.rs"));

            // Synthetic `ev-<id>` on task #1 (which has a subagent transcript) matches nearest transcript call with structured_patch!
            board.conn().execute(
                "INSERT INTO events(task, at, kind, data) VALUES (1, 1798624861, 'hook', ?1)",
                [json!({ "event": "PostToolUse", "tool": "Edit", "about": "src/shared.rs" }).to_string()],
            )?;
            let ev_id: i64 = board.conn().last_insert_rowid();
            let ev_call_id = format!("ev-{ev_id}");
            let matched_tool = tool(
                &board,
                &json!({ "board_id": board_id, "task_id": 1, "call_id": ev_call_id }),
            )?;
            assert_eq!(matched_tool["call_id"], ev_call_id);
            assert_eq!(matched_tool["name"], "Edit");
            assert!(matched_tool["structured_patch"]
                .as_str()
                .unwrap()
                .contains("+V: u32 = 2"));

            Ok(())
        })();

        match prev_home {
            Some(v) => std::env::set_var("ENTOMATICA_HOME", v),
            None => std::env::remove_var("ENTOMATICA_HOME"),
        }
        match prev_task {
            Some(v) => std::env::set_var("ENTOMATICA_TASK", v),
            None => std::env::remove_var("ENTOMATICA_TASK"),
        }
        res
    }
}
