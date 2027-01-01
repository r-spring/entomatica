//! Provider hook handler: translates Claude Code and Codex JSON hook events into board state.
//!
//! Regex-free state transitions, question detection, tool labels, billing/limit classifiers, and
//! Claude transcript title extraction written directly to the board.

use crate::board::{background, Board, Hooked, Step};
use crate::{attach, handoff, limits, provider, util::{fsx, hash, path, text}};
use anyhow::Result;
use serde_json::{json, Value};
use std::{env, ffi::OsStr, fs::{self, File}, io::{self, Read, Seek, SeekFrom}, path::{Path, PathBuf}};

const LARGEST: u64 = 4 << 20;
const TRANSCRIPT: u64 = 64 << 20;
const TITLE_TAIL: usize = 512 << 10;
const CODEX_INDEX_TAIL: usize = 2 << 20;
const GROK_SUMMARY_CAP: usize = 256 << 10;
const MAX_GROK_SESSION_DIRS: usize = 512;
const TITLE: usize = 80;
const REPEAT_WINDOW: &str = "repeat.window";

fn tagged(p: &str, tag: &str) -> bool {
    p.trim_start().strip_prefix('<').and_then(|r| r.strip_prefix(tag)).is_some_and(|r| r.starts_with(|c: char| c == '>' || c.is_whitespace()))
}
pub(crate) fn not_typed(prompt: &str) -> bool {
    const TAGS: [&str; 17] = [
        "task-notification", "system-reminder", "teammate-message", "cross-session-message", "agent-message",
        "browser_instruction", "ide_opened_file", "ide_selection", "local-command-caveat", "local-command-stdout",
        "local-command-stderr", "command-name", "command-message", "command-args", "bash-input", "bash-stdout", "bash-stderr",
    ];
    prompt.trim_start().strip_prefix("[Request interrupted").is_some_and(|r| !r.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
        || TAGS.iter().any(|t| tagged(prompt, t))
}
fn arrived(p: &str) -> Option<&'static str> {
    if tagged(p, "task-notification") { Some("A background task reported back") }
    else if ["teammate-message", "cross-session-message", "agent-message"].iter().any(|t| tagged(p, t)) { Some("A message from another session arrived") }
    else { None }
}
fn first_line(s: &str) -> String {
    text::clip_chars(s.lines().map(str::trim).find(|l| !l.is_empty() && !(l.starts_with("<!--") && l.ends_with("-->"))).unwrap_or_default(), 200)
}
fn in_word(b: u8) -> bool { b.is_ascii_alphanumeric() || b == b'_' }
fn clip(s: &str, most: usize) -> String { if s.chars().count() <= most { s.to_owned() } else { text::truncate_chars(s, most - 1, "…") } }
pub(crate) fn fitting(t: &str) -> Option<String> { let t = t.trim(); ((1..=TITLE).contains(&t.chars().count()) && !t.chars().any(char::is_control)).then(|| t.to_owned()) }
fn engine_name() -> String {
    provider::engine()
        .map(|p| {
            if cfg!(windows) {
                format!("\"{}\"", path::forward(&p))
            } else {
                text::posix_single_quote(&p.to_string_lossy())
            }
        })
        .unwrap_or_else(|_| "entomatica".into())
}
pub(crate) fn subagent_roles(project: &Path) -> Result<bool> {
    Ok(project.join(".entomatica").join("agents.json").is_file() && !crate::subagent_hooks::load_roles(project)?.is_empty())
}

pub fn asks(reply: &str) -> bool {
    match reply.lines().rev().map(str::trim).find(|l| !l.is_empty()) {
        Some("[CARD:NEEDS_YOU]" | "[CARD:BLOCKED]") => return true, Some("[CARD:READY]") => return false, _ => {}
    }
    let (mut prose, mut code) = (String::new(), false);
    for line in reply.lines() {
        if line.trim_start().starts_with("```") { code = !code; } else if !code { prose.push_str(line); prose.push('\n'); }
    }
    prose.trim_end().ends_with(['?', '？'])
}

fn same(tool: &str, input: Option<&Value>) -> String {
    let given = input.map(Value::to_string).unwrap_or_default();
    let mut buf = Vec::with_capacity(tool.len() + 1 + given.len());
    buf.extend_from_slice(tool.as_bytes()); buf.push(0); buf.extend_from_slice(given.as_bytes());
    hash::fnv1a_hex(&buf)
}

fn changed(tool: &str, input: Option<&Value>) -> Option<String> {
    if !matches!(
        tool,
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
            | "edit_file" | "write_file" | "write_to_file" | "replace_file_content" | "multi_replace_file_content"
    ) { return None; }
    let p = ["file_path", "notebook_path", "path"].iter().find_map(|k| input?.get(k)?.as_str())?;
    Some(text::clip_chars(&p.replace('\\', "/"), 400))
}

fn about(input: Option<&Value>, folder: &str) -> String {
    let Some(input) = input else { return String::new() };
    let raw = ["file_path", "notebook_path", "command", "pattern", "url", "query", "description", "skill", "question"]
        .iter().find_map(|k| input.get(k)?.as_str())
        .or_else(|| input.get("questions")?.get(0)?.get("question")?.as_str())
        .or_else(|| input.get("prompt")?.as_str()).unwrap_or_default();
    let arg = raw.lines().next().unwrap_or_default().trim();
    let (folder_raw, flat) = (folder.replace('\\', "/"), arg.replace('\\', "/"));
    let folder = folder_raw.trim_end_matches('/');
    if !folder.is_empty() && flat.len() > folder.len() + 1 && flat.is_char_boundary(folder.len())
        && flat.as_bytes()[folder.len()] == b'/'
        && (if cfg!(any(windows, target_os = "macos")) {
            flat[..folder.len()].eq_ignore_ascii_case(folder)
        } else {
            &flat[..folder.len()] == folder
        })
    { flat[folder.len() + 1..].to_owned() } else { arg.to_owned() }
}

fn words_at(low: &str, start: usize, words: &[&str], ends: bool) -> bool {
    let (bytes, mut at) = (low.as_bytes(), start);
    for (n, word) in words.iter().enumerate() {
        if n > 0 { let gap = bytes[at..].iter().take_while(|b| b.is_ascii_whitespace()).count(); if gap == 0 { return false; } at += gap; }
        if !low.is_char_boundary(at) || !low[at..].starts_with(word) { return false; }
        at += word.len();
    }
    !(ends && bytes.get(at).is_some_and(|&b| in_word(b)))
}

fn holds(low: &str, words: &[&str], ends: bool) -> bool {
    let (bytes, mut from) = (low.as_bytes(), 0);
    while let Some(found) = low[from..].find(words[0]) {
        let start = from + found; from = start + words[0].len();
        if (start == 0 || !in_word(bytes[start - 1])) && words_at(low, start, words, ends) { return true; }
    }
    false
}

fn testing(low: &str) -> bool {
    const RUNS: &[&[&str]] = &[
        &["npm", "test"], &["npm", "run", "test"], &["npm", "run", "lint"], &["npm", "run", "typecheck"],
        &["npm", "run", "check"], &["npm", "run", "parity"], &["node", "--test"], &["node", "test/"],
        &["pytest"], &["vitest"], &["jest"], &["mocha"], &["cargo", "test"], &["go", "test"],
    ];
    RUNS.iter().any(|w| holds(low, w, false)) || [&["tsc"][..], &["eslint"][..]].iter().any(|w| holds(low, w, true))
}

fn looking(low: &str) -> bool {
    const GIT: &[&str] = &["status", "diff", "log", "show", "branch", "rev-parse"];
    const LOOKS: &[&str] = &["cat", "type", "head", "tail", "ls", "dir", "rg", "grep", "find", "fd", "pwd", "get-content", "get-childitem", "select-string"];
    GIT.iter().any(|s| words_at(low, 0, &["git", s], true)) || LOOKS.iter().any(|w| words_at(low, 0, &[w], true))
}

/// A command as its parts, in lower case, each with whether it sends what it prints to a file. Quoted text is left out,
/// and so is all from a here-document on, so nothing in them is taken for a command.
fn parts(command: &str) -> Vec<(String, bool)> {
    let (mut out, mut part, mut wrote, mut quote) = (Vec::new(), String::new(), false, None);
    let mut left = command.chars().take(4000).peekable();
    while let Some(c) = left.next() {
        if let Some(q) = quote {
            if c == '\\' && q == '"' { left.next(); } else if c == q { quote = None; part.push(c); }
            continue;
        }
        match c {
            '"' | '\'' => { quote = Some(c); part.push(c); }
            '#' if part.is_empty() || part.ends_with(' ') => while left.next_if(|&n| n != '\n').is_some() {},
            '<' if left.peek() == Some(&'<') => {
                // `cat <<EOF > file` names its file after the mark.
                let rest: String = left.by_ref().take_while(|&n| n != '\n').collect();
                wrote |= rest.contains('>');
                break;
            }
            '>' if !part.ends_with(['-', '=']) => {
                while left.next_if(|n| matches!(n, '>' | ' ')).is_some() {}
                let mut to = String::new();
                while let Some(n) = left.next_if(|n| !n.is_whitespace() && !matches!(n, ';' | '|' | ')')) {
                    if n == '"' || n == '\'' { quote = Some(n); break; }
                    to.push(n.to_ascii_lowercase());
                }
                wrote |= !(to.starts_with('&') || matches!(to.as_str(), "/dev/null" | "$null" | "nul"));
            }
            ';' | '|' | '&' | '\n' => out.push((std::mem::take(&mut part), std::mem::take(&mut wrote))),
            c => part.push(c.to_ascii_lowercase()),
        }
    }
    out.push((part, wrote));
    out
}

/// What a shell command was for, for the board's timelines: `test`, `git`, `edit`, `run` or `read`, the first of these
/// that any part of it did.
fn did(command: &str) -> &'static str {
    const PASSED: &[&str] = &["cd", "pushd", "popd", "set-location", "echo", "printf", "write-output", "write-host", "true", "sleep", "start-sleep", "mkdir", "export", "set", "for", "foreach", "done", "fi", "}", ")"];
    const READS: &[&str] = &["cat", "type", "head", "tail", "ls", "dir", "rg", "grep", "find", "fd", "pwd", "sed", "awk", "sort", "uniq", "wc", "cut", "tr", "jq", "diff", "stat", "file", "which", "where", "tree", "nl", "xargs", "less", "more",
        "get-content", "gc", "get-childitem", "gci", "get-item", "get-command", "select-string", "sls", "test-path", "resolve-path", "measure-object", "select-object", "select", "where-object", "foreach-object", "%", "sort-object", "group-object", "format-table", "format-list", "out-string", "convertfrom-json"];
    const EDITS: &[&str] = &["set-content", "add-content", "out-file", "tee", "tee-object", "new-item", "remove-item", "move-item", "copy-item", "rename-item", "rm", "mv", "cp", "touch", "patch", "apply_patch", "truncate"];
    const GIT_READS: &[&str] = &["status", "diff", "log", "show", "branch", "rev-parse", "rev-list", "blame", "ls-files", "grep", "merge-base", "remote", "config", "reflog", "describe", "cat-file"];
    const CHECKS: &[&[&str]] = &[&["cargo", "nextest"], &["cargo", "check"], &["cargo", "clippy"], &["playwright", "test"]];
    const ORDER: [&str; 5] = ["test", "git", "edit", "run", "read"];
    let one = |(part, wrote): (String, bool)| {
        let mut words = part.split_whitespace().map(|w| w.trim_start_matches(['(', '{'])).peekable();
        while words.next_if(|w| w.is_empty() || matches!(*w, "do" | "then" | "else" | "if" | "while" | "sudo" | "time" | "=" | "!") || w.starts_with('$') || (w.contains('=') && !w.starts_with('-'))).is_some() {}
        let Some(first) = words.next() else { return wrote.then_some("edit") };
        let first = first.rsplit(['/', '\\']).next().unwrap_or(first);
        let first = first.strip_suffix(".exe").unwrap_or(first);
        if first == "git" {
            while let Some(w) = words.next_if(|w| w.starts_with('-')) { if w == "-c" { words.next(); } }
            return Some(if words.next().is_some_and(|w| !GIT_READS.contains(&w)) { "git" } else if wrote { "edit" } else { "read" });
        }
        if PASSED.contains(&first) { return wrote.then_some("edit"); }
        if EDITS.contains(&first) || (first == "sed" && words.any(|w| w.starts_with("-i") || w == "--in-place")) { return Some("edit"); }
        if READS.contains(&first) { return Some(if wrote { "edit" } else { "read" }); }
        Some(if testing(&part) || CHECKS.iter().any(|w| holds(&part, w, true)) { "test" } else { "run" })
    };
    let found: Vec<&str> = parts(command).into_iter().filter_map(one).collect();
    ORDER.into_iter().find(|k| found.contains(k)).unwrap_or("run")
}

/// What a call was about, in a few words: what the session itself says a command is for, else the command after any `cd`,
/// else the file, the search or the address.
fn subject(command: Option<&str>, input: Option<&Value>, folder: &str) -> String {
    let Some(command) = command else { return about(input, folder) };
    if let Some(said) = input.and_then(|i| i.get("description")?.as_str()).map(first_line).filter(|s| !s.is_empty()) { return said; }
    let line = |s: &str| s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_owned();
    let low = command.trim_start().to_ascii_lowercase();
    if ["cd ", "set-location "].iter().any(|w| low.starts_with(w)) {
        if let Some(at) = command.find(['&', ';', '\n']) {
            let rest = line(command[at..].trim_start_matches(['&', ';', '\n', '\r', ' ']));
            if !rest.is_empty() { return rest; }
        }
    }
    line(command)
}

const TOOL_KINDS: &[(&[&str], &str, &str, &str, &str)] = &[
    (&["read", "read_file", "view"], "Reading", "Reading file", "tool:Read", "Read"),
    (&["grep", "glob", "find"], "Searching", "Searching files", "tool:Search", "Search"),
    (&["ls", "list"], "Listing", "Listing files", "tool:List", "List"),
    (&["edit", "write", "multiedit", "notebookedit", "apply_patch", "edit_file", "write_file"], "Editing", "Editing file", "tool:Edit", "Edit"),
    (&["webfetch", "websearch", "fetch", "search_web", "searchweb"], "Checking web:", "Checking web", "tool:Web", "Web"),
    (&["agent", "task", "dispatch"], "Delegated:", "Delegated subagent", "tool:Agent", "Subagent"),
];

fn tool_step(tool: &str, input: Option<&Value>, folder: &str, failed: bool) -> Step {
    let (arg, low) = (about(input, folder), tool.to_ascii_lowercase());
    let kind = |t: String, k: &str, n: &str| Step { text: clip(&handoff::redact(&t), 80), fold: Some((k.to_owned(), n.to_owned())) };
    let with = |v: &str, b: &str| if arg.is_empty() { b.to_owned() } else { format!("{v} {arg}") };
    if let Some(&(_, v, b, k, n)) = TOOL_KINDS.iter().find(|(names, ..)| names.contains(&low.as_str())) { return kind(with(v, b), k, n); }
    if low.contains("subagent") { return kind(with("Delegated:", "Delegated subagent"), "tool:Agent", "Subagent"); }
    if matches!(low.as_str(), "bash" | "powershell" | "shell" | "terminal" | "exec" | "run" | "run_command") {
        let (cmd, outcome, ended) = (arg.to_ascii_lowercase(), if failed { "fail" } else { "pass" }, if failed { " (fail)" } else { "" });
        return if testing(&cmd) { let s = format!("running tests ({outcome})"); kind(s.clone(), &format!("tool:Test:{outcome}"), &s) }
            else if looking(&cmd) { kind(format!("Checking {arg}"), "tool:Read", "Read") }
            else if words_at(&cmd, 0, &["git"], true) { kind(format!("Running {arg}{ended}"), "tool:Git", "Git") }
            else { kind(format!("Running {arg}{ended}"), &format!("tool:Shell:{}", cmd.split_whitespace().next().unwrap_or("shell")), "Shell") };
    }
    Step { text: clip(&handoff::redact(format!("{tool} {arg}").trim()), 80), fold: None }
}

fn todos(input: Option<&Value>) -> Option<Value> {
    Some(Value::Array(input?.get("todos")?.as_array()?.iter().take(20).filter_map(|t| Some(json!({
        "content": text::clip_chars(t.get("content")?.as_str()?, 120),
        "status": t.get("status").and_then(Value::as_str).unwrap_or("pending"),
    }))).collect()))
}

pub fn billing(s: &str) -> Option<String> {
    const DUE: [&str; 4] = ["past due", "past_due", "past-due", "pastdue"];
    const NEAR: [(&str, &[&str], bool); 5] = [
        ("subscription", &["expired", "inactive", "suspended", "canceled", "cancelled", "unpaid"], true),
        ("billing", &["error", "issue", "required", "disabled", "locked", "inactive", "hard limit", "hard_limit", "hard-limit", "hardlimit"], true),
        ("payment", &["required", "failed", "overdue", "declined"], true),
        ("credit balance", &["too low", "exhausted", "empty", "zero"], false),
        ("account", &["suspended", "delinquent", "unpaid"], true),
    ];
    const WHOLE: [&str; 4] = ["insufficient_quota", "insufficient quota", "payment_required", "billing_hard_limit_reached"];
    let says = |low: &str| {
        let near = NEAR.iter().any(|(lead, ends, due)| {
            let mut from = 0;
            while let Some(found) = low[from..].find(lead) {
                let after = from + found + lead.len(); from = after;
                let within = |e: &&str| low[after..].find(*e).is_some_and(|i| low[after..after + i].chars().count() <= 30);
                if ends.iter().any(within) || (*due && DUE.iter().any(within)) { return true; }
            }
            false
        });
        let refused = low.match_indices("http").any(|(at, _)| (at == 0 || !in_word(low.as_bytes()[at - 1]))
            && { let r = low[at + 4..].trim_start(); r.starts_with("402") && !r[3..].bytes().next().is_some_and(in_word) });
        near || refused || WHOLE.iter().any(|w| holds(low, &[w], true))
    };
    Some(text::clip_chars(&handoff::redact(s.lines().map(str::trim).find(|l| says(&l.to_ascii_lowercase()))?), 160))
}

pub fn limited(provider: &str, reply: &str, error: &str) -> Option<String> {
    let raw = format!("{reply}\n{error}");
    if billing(&raw).is_some() { return None; }
    let low = raw.to_ascii_lowercase();
    const NOT_A_LIMIT: &[&str] = &[
        "authentication_failed", "oauth_org_not_allowed", "server_error", "invalid_request",
        "at capacity", "revoked", "refresh_token_reused", "invalid_grant", "selectable model",
        "no such host", "enotfound", "econnrefused", "quota summary could not load",
        "past due", "past_due", "credit balance",
    ];
    if NOT_A_LIMIT.iter().any(|w| low.contains(w)) { return None; }
    let named = ["hit your ", "reached your "].iter().find_map(|lead| {
        let from = low.find(lead)? + lead.len();
        let len = low[from..].find("limit")?;
        (len <= 40).then(|| (from, low[from..from + len].trim().to_owned()))
    });
    let general = error.trim() == "rate_limit" || holds(&low, &["429"], true)
        || ["rate limit", "rate-limit", "ratelimit", "usage limit", "usage-limit", "quota"].iter().any(|w| low.contains(w));
    if named.is_none() && !general { return None; }
    let which = match named.as_ref().map(|(_, n)| n.as_str()) { None | Some("" | "usage" | "rate") => "a usage limit".into(), Some(n) => format!("the {n} limit") };
    let rest_of_line = |from: usize| { let r = &raw[from..]; &r[..r.find(['\r', '\n']).unwrap_or(r.len())] };
    let resets = match &named {
        Some((from, _)) => { let l = rest_of_line(*from); l.to_ascii_lowercase().find("resets ").map(|i| &l[i..]) }
        None => low.find("try again at ").map(rest_of_line),
    }.map(|s| text::clip_chars(s.trim().trim_end_matches('.'), 80)).filter(|s| !s.is_empty());
    let who = match provider { "claude" => "Claude", "codex" => "Codex", "grok" => "Grok", "antigravity" => "Antigravity", o => o };
    Some(match resets { Some(r) => format!("{who} stopped at {which}: {r}"), None => format!("{who} stopped at {which}") })
}

fn claude_title(db: &Board, task: u32, p: &str, session: &str) -> Option<String> {
    let path = Path::new(p);
    if session.is_empty() || path.file_name()? != OsStr::new(&format!("{session}.jsonl")) { return None; }
    let meta = path.symlink_metadata().ok()?;
    let len = meta.len();
    if !meta.is_file() || len > TRANSCRIPT { return None; }
    const CURSOR_KEY: &str = "title.cursor";
    let prev = db.fact(task, CURSOR_KEY).ok().flatten().and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let (mut offset, mut given, mut made) = match prev.as_ref().filter(|v| v["path"].as_str() == Some(p)) {
        Some(v) => (
            v["offset"].as_u64().unwrap_or(0),
            v["given"].as_str().map(str::to_owned),
            v["made"].as_str().map(str::to_owned),
        ),
        None => (0, None, None),
    };
    if offset == len && prev.as_ref().is_some_and(|v| v["path"].as_str() == Some(p)) {
        return given.or(made);
    }
    let (bytes, on_boundary) = if offset > 0 && offset < len {
        let delta = (len - offset).min(TITLE_TAIL as u64);
        let start = len - delta;
        let Ok(mut f) = File::open(path) else { return given.or(made) };
        if f.seek(SeekFrom::Start(start)).is_err() { return given.or(made); }
        let mut buf = Vec::with_capacity(delta as usize);
        if f.take(delta).read_to_end(&mut buf).is_err() { return given.or(made); }
        (buf, start == offset)
    } else {
        (given, made) = (None, None);
        fsx::read_tail_bytes(path, TITLE_TAIL).ok()?
    };
    let complete_len = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let base_offset = len.saturating_sub(bytes.len() as u64);
    offset = base_offset + complete_len as u64;
    for line in bytes[..complete_len].split(|&b| b == b'\n').skip(usize::from(!on_boundary)) {
        if !line.windows(7).any(|w| w == b"-title\"") { continue; }
        let Ok(entry) = serde_json::from_slice::<Value>(line) else { continue };
        let (slot, key) = match entry.get("type").and_then(Value::as_str) { Some("custom-title") => (&mut given, "customTitle"), Some("ai-title") => (&mut made, "aiTitle"), _ => continue };
        if let Some(t) = entry.get(key).and_then(Value::as_str).and_then(fitting) { *slot = Some(t); }
    }
    let _ = db.set_fact(task, CURSOR_KEY, &json!({ "path": p, "offset": offset, "given": given, "made": made }).to_string());
    given.or(made)
}

fn codex_index_path(transcript_path: &str) -> Option<PathBuf> {
    let tp = transcript_path.trim();
    if !tp.is_empty() {
        for ancestor in Path::new(tp).ancestors() {
            if ancestor.file_name() == Some(OsStr::new("sessions")) {
                return ancestor.parent().map(|home| home.join("session_index.jsonl"));
            }
        }
    }
    env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::home::user().ok().map(|u| u.join(".codex")))
        .map(|home| home.join("session_index.jsonl"))
}

pub(crate) fn codex_title(db: &Board, task: u32, transcript_path: &str, session: &str) -> Option<String> {
    let index = codex_index_path(transcript_path)?;
    codex_title_in(db, task, &index, session)
}

fn codex_title_in(db: &Board, task: u32, index: &Path, session: &str) -> Option<String> {
    let session = session.trim();
    if session.is_empty() || path::is_symlink_or_reparse(index) { return None; }
    let meta = index.symlink_metadata().ok()?;
    let len = meta.len();
    if !meta.is_file() || len > TRANSCRIPT { return None; }
    const CURSOR_KEY: &str = "title.cursor";
    let key_path = path::forward(index);
    let prev = db.fact(task, CURSOR_KEY).ok().flatten().and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let matched_prev = prev.as_ref().filter(|v| {
        v["path"].as_str() == Some(key_path.as_str()) && v["session"].as_str() == Some(session)
    });
    let (mut offset, mut found) = match matched_prev {
        Some(v) => (v["offset"].as_u64().unwrap_or(0), v["title"].as_str().map(str::to_owned)),
        None => (0, None),
    };
    if offset == len && matched_prev.is_some() { return found; }
    let (bytes, on_boundary) = if offset > 0 && offset < len {
        let delta = (len - offset).min(CODEX_INDEX_TAIL as u64);
        let start = len - delta;
        let Ok(mut f) = File::open(index) else { return found };
        if f.seek(SeekFrom::Start(start)).is_err() { return found; }
        let mut buf = Vec::with_capacity(delta as usize);
        if f.take(delta).read_to_end(&mut buf).is_err() { return found; }
        (buf, start == offset)
    } else {
        found = None;
        fsx::read_tail_bytes(index, CODEX_INDEX_TAIL).ok()?
    };
    let complete_len = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let base_offset = len.saturating_sub(bytes.len() as u64);
    offset = base_offset + complete_len as u64;
    let needle = session.as_bytes();
    for line in bytes[..complete_len].split(|&b| b == b'\n').skip(usize::from(!on_boundary)) {
        if !line.windows(needle.len()).any(|w| w == needle) { continue; }
        let Ok(entry) = serde_json::from_slice::<Value>(line) else { continue };
        if entry.get("id").and_then(Value::as_str) != Some(session) { continue; }
        if let Some(t) = entry.get("thread_name").and_then(Value::as_str).and_then(fitting) { found = Some(t); }
    }
    let _ = db.set_fact(task, CURSOR_KEY, &json!({ "path": key_path, "session": session, "offset": offset, "title": found }).to_string());
    found
}

fn safe_grok_session(session: &str) -> bool {
    let b = session.as_bytes();
    !b.is_empty() && b.len() <= 100 && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(*c, b'.' | b'_' | b'-'))
}

fn read_grok_summary_title(summary: &Path) -> Option<String> {
    let raw = fsx::read_regular_utf8_capped(summary, GROK_SUMMARY_CAP, "grok summary.json").ok()?;
    let val: Value = serde_json::from_str(text::strip_bom(&raw)).ok()?;
    val.get("generated_title").and_then(Value::as_str).and_then(fitting)
        .or_else(|| val.get("session_summary").and_then(Value::as_str).and_then(fitting))
}

pub(crate) fn grok_title(session: &str, cwd: &str, transcript_path: &str) -> Option<String> {
    let session = session.trim();
    if !safe_grok_session(session) { return None; }
    let tp = transcript_path.trim();
    if !tp.is_empty() {
        let parent = Path::new(tp).parent()?;
        if parent.file_name() == Some(OsStr::new(session)) {
            return read_grok_summary_title(&parent.join("summary.json"));
        }
    }
    let home = env::var_os("GROK_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::home::user().ok().map(|u| u.join(".grok")))?;
    grok_title_in(&home, session, cwd)
}

fn grok_title_in(home: &Path, session: &str, cwd: &str) -> Option<String> {
    if !safe_grok_session(session) { return None; }
    let root = home.join("sessions");
    let cwd = cwd.trim();
    if !cwd.is_empty() {
        let direct = root.join(text::percent_encode(cwd)).join(session).join("summary.json");
        if let Some(t) = read_grok_summary_title(&direct) { return Some(t); }
        if cfg!(windows) && cwd.contains('/') {
            let win_direct = root.join(text::percent_encode(&cwd.replace('/', "\\"))).join(session).join("summary.json");
            if let Some(t) = read_grok_summary_title(&win_direct) { return Some(t); }
        }
        let want = path::norm_key(Path::new(cwd));
        for entry in fs::read_dir(&root).ok()?.flatten().take(MAX_GROK_SESSION_DIRS) {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) { continue; }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
            if path::norm_key(Path::new(&text::percent_decode(&name))) != want { continue; }
            if let Some(t) = read_grok_summary_title(&entry.path().join(session).join("summary.json")) { return Some(t); }
        }
        return None;
    }
    for entry in fs::read_dir(&root).ok()?.flatten().take(MAX_GROK_SESSION_DIRS) {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) { continue; }
        if let Some(t) = read_grok_summary_title(&entry.path().join(session).join("summary.json")) { return Some(t); }
    }
    None
}

pub(crate) fn delegation_brief(db: &Board, task: u32) -> Option<String> {
    use crate::board::delegation::{auto_delegate_enabled, default_limits, TOTAL};
    let own = db.grant(task).ok().flatten();
    let grant = if own.is_some() || !auto_delegate_enabled(db) { own? }
        else if let Some(h) = db.under_grant(task).ok()? { db.grant(h).ok().flatten()? }
        else { let l = default_limits(db); json!({ "open": l.open, "total": l.total.unwrap_or(TOTAL), "depth": l.depth, "running": l.running, "used": { "total": 0 } }) };
    let n = |k: &str| grant[k].as_u64().unwrap_or(0);
    Some(format!(
        "The user lets task #{task} delegate: start, stop, edit and close the tasks this session opens, \
         and those they open. Open one with  add --prompt-file FILE \"Title\"  (it goes under this task, \
         with a permission no wider than its parent's); start it with  start ID  (it runs held or in its \
         provider's panel, where the user can watch it); stop it with  stop ID; change one that has not \
         started with  edit ID  and --prompt-file, --model, --effort or a narrower --permission; close one \
         in Review whose work is in the project's branch already with  close ID; delete one that is \
         queued and has never run with  delete ID. Limits: {} open at once, \
         {} in all ({} opened so far), {} level{} deep, {} running at once. When a task you opened ends \
         its turn, asks a question or ends, you are left a message (receive). Everything you do to \
         another task is recorded on both tasks, where the user reads it.{} To ask a model \
         of any provider, when the user wants one consulted, run  consult --provider {} --prompt-file FILE  (and --model, --effort): it opens a subtask that the user \
         can watch, waits and prints the answer, or says how to go on waiting. Prefer it to running \
         another provider's program yourself.",
        n("open"), n("total"), grant["used"]["total"].as_u64().unwrap_or(0), n("depth"), if n("depth") == 1 { "" } else { "s" }, n("running"),
        if auto_delegate_enabled(db) { "" } else { " Do not act on tasks you did not open." },
        provider::PROVIDERS.join("|"),
    ))
}

pub(crate) fn brief(db: &Board, task: u32, isolated: Option<&str>) -> String {
    let command = engine_name();
    let ps_hint = if cfg!(windows) && command.starts_with('"') { format!(" (in PowerShell, prefix the quoted path with  & {command})") } else { String::new() };
    let fenced = isolated.map_or_else(String::new, |project| format!(
        " This task has its own worktree. The project's own folder ({project}) moves forward \
         only by a fast-forward: commit here, then run  git merge --ff-only  there. Other \
         git commands that change that folder are refused."
    ));
    let others = if crate::board::delegation::auto_delegate_enabled(db) {
        "When the user asks for it, act on any other task yourself, on this board or another, whoever \
         opened it: type ID --text T --enter, stop ID, start ID, edit ID, requeue ID, continue ID, done ID, \
         close ID, check ID, finish ID, merge ID, discard ID, delete ID. Put the task's number right after \
         the command. boards lists every board on this computer with its open tasks, and --project DIR \
         before a command names the board it works on. Each act is recorded on both tasks. Trusting a \
         board is the user's alone."
    } else {
        "Typing into, stopping and trusting are the user's alone, and starting and deleting tasks are the \
         user's decisions unless they tell you otherwise."
    };
    let base = format!(
        "This session is task #{task} on an Entomatica board. The board's command is {command}{ps_hint} \
         (run it with no arguments for help). From this session you may: list the board (list), \
         read a task (show ID), read another session's terminal (screen ID), queue a subtask of \
         this one (add --parent self --prompt-file FILE \"Title\"), leave a message for another \
         task (send ID --text ...), read messages left for you (receive), wait for tasks \
         (wait --ids A,B), list the project's handoff docs (handoffs), and read the board's \
         record of a finished task (reference ID). {others}{fenced}"
    );
    match delegation_brief(db, task) { Some(more) => format!("{base} {more}"), None => base }
}

pub fn run(db: &mut Board, provider: &str, task: Option<u32>, attempt: Option<u32>) -> Result<()> {
    let num = |k: &str| env::var(k).ok().and_then(|v| v.parse::<u32>().ok());
    let (Some(task), Some(attempt)) = (task.or_else(|| num("ENTOMATICA_TASK")), attempt.or_else(|| num("ENTOMATICA_ATTEMPT"))) else { return Ok(()); };
    let mut raw = String::new();
    io::stdin().lock().take(LARGEST).read_to_string(&mut raw)?;
    let Ok(event) = serde_json::from_str::<Value>(&raw) else { return Ok(()) };
    let word = |k: &str| event.get(k).and_then(Value::as_str).unwrap_or_default();
    let (name, inner) = (word("hook_event_name"), !word("agent_id").is_empty());
    let mut told = told(provider, &event);
    if let Some(left) = told.background.as_mut().filter(|l| !l.commands.is_empty()) {
        left.outputs = background::outputs(left.dir.as_deref(), word("session_id"));
    }
    let transcript_raw = word("transcript_path").trim();
    let transcript_norm = if cfg!(windows) && provider == "codex" && transcript_raw.starts_with('/') && !transcript_raw.starts_with("//") {
        match provider::codex_wsl(db.pref(provider::CODEX_WSL_PREF)?.as_deref()) {
            Some(Some(distro)) => crate::wsl::from_wsl(transcript_raw, &distro),
            _ => transcript_raw.to_owned(),
        }
    } else {
        transcript_raw.to_owned()
    };
    if !inner && matches!(name, "UserPromptSubmit" | "Stop" | "StopFailure") && !db.named(task).unwrap_or(true) {
        told.title = match provider {
            "claude" => claude_title(db, task, transcript_raw, word("session_id")),
            "codex" => codex_title(db, task, &transcript_norm, word("session_id")),
            "grok" => grok_title(word("session_id"), word("cwd"), transcript_raw),
            _ => None,
        };
    }
    if !inner && told.attention == Some("asked") && !(name == "Notification" && db.attention(task)? == "asked") {
        let tp = word("transcript_path").trim();
        let before = if tp.is_empty() {
            String::new()
        } else {
            crate::activity::partial_reply_bounded(Path::new(tp), crate::board::TURN_TEXT, 64 * 1024).unwrap_or_default()
        };
        let text = [before, tool_asks(&event)].into_iter().filter(|s| !s.trim().is_empty()).collect::<Vec<_>>().join("\n\n");
        db.set_fact(task, "said", &json!({ "attempt": attempt, "text": text }).to_string())?;
    }
    let taken = db.hooked(task, attempt, &told.hooked())?;
    if taken && !inner && !transcript_norm.is_empty() && db.fact(task, "transcript.path")?.as_deref() != Some(transcript_norm.as_str()) {
        db.set_fact(task, "transcript.path", &transcript_norm)?;
    }
    if taken && !inner { after_ingested(db, provider, task, name, &told)?; }
    let attention = if taken && name == "Stop" && !inner && db.attention(task)? == "background" { Some("background") } else { told.attention };
    after(db, provider, task, attempt, &event, attention)
}

pub(crate) fn after_ingested(db: &mut Board, provider: &str, task: u32, name: &str, told: &Told) -> Result<()> {
    if told.inner { return Ok(()); }
    repeating(db, task, name, told)?;
    if told.limit.is_some() || name == "Stop" {
        let account: String = db.conn().query_row("SELECT account FROM tasks WHERE id=?1", [task], |r| r.get(0)).unwrap_or_default();
        match (name, &told.limit) {
            (_, Some(t)) => limits::note_for(provider, &account, t, task, &db.project),
            ("Stop", None) => limits::ended_for(provider, &account),
            _ => {}
        }
    }
    if let Some(doc) = told.file.as_deref().and_then(|f| handoff::written(&db.project, f)) {
        db.set_fact(task, "handoff", &doc)?;
    }
    Ok(())
}

fn tool_asks(event: &Value) -> String {
    let input = &event["tool_input"];
    match event["tool_name"].as_str().unwrap_or_default() {
        "AskUserQuestion" => input["questions"].as_array().into_iter().flatten().flat_map(|q| {
            q["question"].as_str().map(str::to_owned).into_iter().chain(q["options"].as_array().into_iter().flatten().map(|o| {
                let lbl = o["label"].as_str().unwrap_or_default();
                match o["description"].as_str().filter(|s| !s.is_empty()) { Some(d) => format!("- {lbl}: {d}"), None => format!("- {lbl}") }
            }))
        }).collect::<Vec<_>>().join("\n"),
        "ExitPlanMode" => input["plan"].as_str().unwrap_or_default().to_owned(),
        _ => String::new(),
    }
}

fn repeating(db: &mut Board, task: u32, name: &str, told: &Told) -> Result<()> {
    let threshold = crate::fence::repeat_threshold(db.pref(crate::fence::REPEAT_PREF)?.as_deref());
    if threshold == 0 { return Ok(()); }
    let window: Vec<Value> = match (name, &told.tool) {
        ("UserPromptSubmit", _) => Vec::new(),
        ("PostToolUse" | "PostToolUseFailure", Some((tool, h))) => {
            let mut kept: Vec<Value> = db.fact(task, REPEAT_WINDOW)?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            let mut call = json!({ "hook_event_name": name, "tool_name": tool, "hash": h });
            if let Some(step) = &told.step { call["desc"] = json!(step.text); }
            kept.push(call);
            if kept.len() > threshold as usize { kept.drain(..kept.len() - threshold as usize); }
            kept
        }
        _ => return Ok(()),
    };
    let Some(repeat) = crate::fence::repeat_stop(&window, threshold) else {
        return db.set_fact(task, REPEAT_WINDOW, &Value::Array(window).to_string());
    };
    let stopped = if db.is_held(task).unwrap_or(false) { attach::stop(db, task) } else { db.ask_stop(task).map(|_| ()) };
    match stopped {
        Ok(()) => { db.set_fact(task, REPEAT_WINDOW, "[]")?; db.record(task, "paused_repeating", &repeat.line())?; }
        Err(err) => { db.set_fact(task, REPEAT_WINDOW, &Value::Array(window).to_string())?; db.record(task, "repeat_stop_failed", &format!("{}: {err:#}", repeat.line()))?; }
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Told {
    pub attention: Option<&'static str>, pub line: Option<String>, pub session: Option<String>, pub note: String,
    pub prompt: Option<String>, pub reply: Option<String>, pub tool: Option<(String, String)>, pub failed: bool,
    pub file: Option<String>, pub agents: i32, pub todos: Option<Value>, pub limit: Option<String>,
    pub billing: Option<String>, pub step: Option<Step>, pub title: Option<String>, pub turn: Option<bool>,
    pub stop: bool, pub background: Option<background::Left>, pub agent: Option<String>, pub inner: bool,
    pub who: Option<String>, pub asks: Option<String>, pub ran: Option<i64>, pub reopened: bool,
}

impl Told {
    pub(crate) fn hooked(&self) -> Hooked<'_> {
        Hooked {
            step: self.step.clone(), attention: self.attention, line: self.line.as_deref(), session: self.session.as_deref(),
            note: self.note.clone(), prompt: self.prompt.as_deref(), reply: self.reply.as_deref(),
            tool: self.tool.as_ref().map(|(n, h)| (n.as_str(), h.clone())), failed: self.failed, file: self.file.clone(),
            agents: self.agents, todos: self.todos.clone(), limit: self.limit.as_deref(), billing: self.billing.as_deref(),
            title: self.title.clone(), turn: self.turn, stop: self.stop, background: self.background.clone(),
            agent: self.agent.clone(), inner: self.inner, who: self.who.as_deref(), asks: self.asks.clone(), ran: self.ran, reopened: self.reopened,
        }
    }
}

pub(crate) fn told(provider: &str, event: &Value) -> Told {
    let word = |k: &str| event.get(k).and_then(Value::as_str).unwrap_or_default();
    let (name, tool, inner, input) = (word("hook_event_name"), word("tool_name"), !word("agent_id").is_empty(), event.get("tool_input"));
    let plain = |s: String| Some(Step { text: clip(&handoff::redact(&s), 80), fold: None });
    let mut note = json!({ "event": name });
    for (k, v) in [("tool", tool), ("agent", word("agent_type")), ("source", word("source"))] { if !v.is_empty() { note[k] = json!(v); } }
    let mut told = Told { session: Some(word("session_id")).filter(|s| !s.is_empty() && !inner).map(str::to_owned), inner, ..Told::default() };
    let mut line: Option<String> = None;
    match name {
        "UserPromptSubmit" if !inner => {
            let raw = word("prompt");
            let prompt = if not_typed(raw) { text::clip_chars(raw, 500) } else { raw.to_owned() };
            let arr = arrived(raw);
            told.attention = Some("working");
            line = Some(arr.map_or_else(|| first_line(raw), str::to_owned));
            told.step = plain(arr.map_or_else(|| format!("Prompt: {}", first_line(&prompt)), str::to_owned));
            told.prompt = Some(prompt);
        }
        "PostToolUse" | "PostToolUseFailure" => {
            let failed = name == "PostToolUseFailure";
            if !inner { told.attention = Some("working"); line = Some(tool.to_owned()); }
            if !tool.is_empty() {
                let step = tool_step(tool, input, word("cwd"), failed);
                // The record keeps what the call was about, and what a command was for, so the board can say what the time went on.
                let command = input.and_then(|i| i.get("command")?.as_str());
                if let Some(c) = command { note["did"] = json!(did(c)); }
                let subject = subject(command, input, word("cwd"));
                if !subject.is_empty() { note["about"] = json!(clip(&handoff::redact(&subject), 80)); }
                if !inner { told.step = Some(step); }
                told.tool = Some((tool.to_owned(), same(tool, input)));
                told.failed = failed; told.file = changed(tool, input);
                if tool == "TodoWrite" && !inner { told.todos = todos(input); }
            }
        }
        "PreToolUse" | "PermissionRequest" => {
            told.attention = Some("asked");
            let msg = match tool { "AskUserQuestion" => "Asked you something".into(), "ExitPlanMode" => "Has a plan for you to approve".into(), "" => "Waiting for your permission".into(), t => format!("Wants to use {t}") };
            if !inner { told.step = plain(msg.clone()); }
            line = Some(msg);
        }
        "Notification" => {
            told.attention = Some("asked");
            let msg = first_line(word("message"));
            if !msg.is_empty() { if !inner { told.step = plain(msg.clone()); } line = Some(msg); }
        }
        "Stop" if !inner => {
            let (reply, fl) = (word("last_assistant_message"), first_line(word("last_assistant_message")));
            told.attention = Some("idle");
            told.step = plain(if fl.is_empty() { "Finished turn".into() } else { format!("Finished turn: {fl}") });
            told.reply = Some(reply.to_owned());
            if provider == "claude" { told.background = Some(background::left(event)); }
            line = Some(fl);
        }
        "StopFailure" if !inner => {
            let (reply_msg, err) = (word("last_assistant_message"), word("error"));
            let fl_err = first_line(err);
            told.attention = Some("idle");
            let mut l = format!("Stopped on an error: {fl_err}");
            told.limit = limited(provider, reply_msg, err);
            if let Some(lim) = &told.limit { l = lim.clone(); note["limit"] = json!(true); }
            told.billing = billing(&format!("{reply_msg}\n{err}")).map(|s| format!("Stopped on a billing or subscription problem: {s}"));
            if let Some(b) = &told.billing { l = b.clone(); }
            told.step = plain(if fl_err.is_empty() { "Stopped with error: API error".into() } else { format!("Stopped with error: {fl_err}") });
            told.reply = Some(l.clone()); line = Some(l);
        }
        "Interrupt" if !inner => { told.attention = Some("idle"); told.step = plain("Interrupted".into()); line = Some("Interrupted".into()); }
        "SessionStart" if !inner => {
            let src = word("source");
            told.step = match src {
                "compact" => Some(Step { text: "Compacted context".into(), fold: Some(("life:Compact".into(), "Compacted context".into())) }),
                "resume" => plain("Resumed session".into()), "" => plain("Started session".into()), s => plain(format!("Started session ({s})")),
            };
            told.reopened = matches!(provider, "claude" | "codex") && src == "resume";
        }
        "SubagentStart" => { told.agents = 1; told.agent = Some(word("agent_id")).filter(|id| background::plain_id(id)).map(str::to_owned); }
        "SubagentStop" => told.agents = -1,
        _ => {}
    }
    told.line = line.filter(|s| !s.is_empty());
    told.note = note.to_string();
    if inner {
        told.who = Some(word("agent_id").to_owned());
        told.asks = (told.attention == Some("asked")).then(|| same(tool, input));
        told.ran = event.get("duration_ms").and_then(Value::as_f64).map(|ms| ms as i64);
    } else if !name.is_empty() && !matches!(name, "Notification" | "SubagentStart" | "SubagentStop") {
        told.turn = Some(matches!(name, "Stop" | "StopFailure" | "Interrupt"));
        told.stop = name == "Stop";
    }
    told
}

fn sanitize_paste(prompt: &str) -> String {
    let (mut rest, mut out) = (prompt.trim(), String::with_capacity(prompt.len()));
    while !rest.is_empty() {
        if let Some(after) = ["\x1b[200~", "\x1b[201~", "\u{9b}200~", "\u{9b}201~"].iter().find_map(|s| rest.strip_prefix(s)) { rest = after; }
        else if let Some(after) = rest.strip_prefix("\r\n") { out.push('\r'); rest = after; }
        else {
            let c = rest.chars().next().unwrap();
            rest = &rest[c.len_utf8()..];
            if c == '\n' { out.push('\r'); } else if c == '\r' || c == '\t' || !c.is_control() { out.push(c); }
        }
    }
    out
}

fn after(db: &mut Board, provider: &str, task: u32, attempt: u32, event: &Value, attention: Option<&str>) -> Result<()> {
    let word = |k: &str| event.get(k).and_then(Value::as_str).unwrap_or_default();
    let (name, inner) = (word("hook_event_name"), !word("agent_id").is_empty());
    if inner { return Ok(()); }
    let command = engine_name();
    let ps_hint = if cfg!(windows) && command.starts_with('"') { format!("  (in PowerShell: & {command} receive)") } else { String::new() };
    let hint = format!("Messages were left for this task. Read them with  {command} receive{ps_hint}");
    match (name, provider) {
        ("PostToolUse", "claude") if db.unread(task, true)? > 0 => println!("{}", json!({ "hookSpecificOutput": { "hookEventName": "PostToolUse", "additionalContext": hint } })),
        ("Stop", _) if attention == Some("idle") && !asks(word("last_assistant_message")) && db.unread(task, false)? > 0 => {
            if db.is_held(task).unwrap_or(false) {
                let _ = attach::type_later(db, task, &hint, 300);
            } else if provider == "claude" {
                let task_row = db.task(task).ok();
                if task_row.as_ref().is_some_and(|t| db.in_claude_panel(t).unwrap_or(false)) {
                    let _ = db.leave_line(task, &hint);
                }
            }
        }
        _ => {}
    }
    if name == "SessionStart" && provider == "claude" {
        if word("source") == "startup" && db.is_held(task).unwrap_or(false) {
            if let Some(prompt) = db.prompt_once(task, attempt)? {
                let paste = format!("\x1b[200~{}\x1b[201~", sanitize_paste(&prompt));
                if let Err(err) = attach::type_later(db, task, &paste, 1200) {
                    let _ = db.conn().execute(
                        "DELETE FROM events WHERE task=?1 AND kind='prompt' AND data=?2",
                        rusqlite::params![task, attempt.to_string()],
                    );
                    eprintln!("entomatica: could not deliver opening prompt to held task #{task}: {err:#}");
                }
            }
        }
        let project = db.is_isolated(task).ok().filter(|&iso| iso).map(|_| path::forward(&crate::session::plain(&db.project)));
        println!("{}", json!({ "hookSpecificOutput": { "hookEventName": "SessionStart", "additionalContext": brief(db, task, project.as_deref()) } }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{did, subject};
    use serde_json::json;

    #[test]
    fn a_command_is_named_by_what_it_was_for() {
        for (command, kind) in [
            ("cd C:/work && git status --short; sed -n 1,20p src/a.rs 2>/dev/null | head", "read"),
            ("rg pytest > $null", "read"),
            ("git -C \"C:/a b\" log --oneline 2>&1", "read"),
            ("Get-Content a.md | Select-Object -First 3", "read"),
            ("cat > src/a.rs <<'EOF'\ncargo test\nEOF", "edit"),
            ("sed -i 's/a/b/' src/a.rs", "edit"),
            ("Set-Content out.txt 'git push'", "edit"),
            ("git add -A && git commit -m \"cargo test; it's fine\"", "git"),
            ("cargo test --locked > out.txt 2>&1; tail out.txt", "test"),
            ("$env:CI = '1'; npm test", "test"),
            ("& \"C:/x/tool.exe\" list", "run"),
            ("python - <<'EOF'\nopen('a')\nEOF", "run"),
            ("X=1 node build.js", "run"),
            ("echo hi", "run"),
        ] {
            assert_eq!(did(command), kind, "{command}");
        }
    }

    #[test]
    fn a_call_says_what_it_was_about() {
        let of = |input: serde_json::Value| subject(input["command"].as_str(), Some(&input), "C:\\work");
        assert_eq!(of(json!({ "command": "cargo test", "description": "Run the tests" })), "Run the tests");
        assert_eq!(of(json!({ "command": "cd C:/work && cargo test\ngit status" })), "cargo test");
        assert_eq!(of(json!({ "file_path": "C:\\work\\src\\a.rs" })), "src/a.rs");
        assert_eq!(of(json!({ "todos": [] })), "");
    }

    #[test]
    fn codex_title_reads_session_index_incrementally_from_transcript_home() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (project, codex_home) = (root.join("repo"), root.join("codex-home"));
        let sess_dir = codex_home.join("sessions").join("2026").join("12").join("27");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&sess_dir).unwrap();
        super::Board::init(&project, 2).unwrap();
        let mut db = super::Board::open(&project).unwrap();
        let id = db.add(None, false, false, &crate::board::Fields {
            provider: Some("codex".into()), prompt: Some("Fix parser".into()), ..crate::board::Fields::default()
        }).unwrap();
        let rollout = sess_dir.join("rollout-2026-12-27-thread-abc.jsonl");
        std::fs::write(&rollout, "").unwrap();
        let index = codex_home.join("session_index.jsonl");
        std::fs::write(&index, format!(
            "{}\n{}\n",
            json!({ "id": "other-thread", "thread_name": "Ignore other", "updated_at": "2026-12-27T01:00:00Z" }),
            json!({ "id": "thread-abc", "thread_name": "First Codex Title", "updated_at": "2026-12-27T01:01:00Z" }),
        )).unwrap();
        let tp = rollout.to_string_lossy().into_owned();
        assert_eq!(super::codex_title(&db, id, &tp, "thread-abc").as_deref(), Some("First Codex Title"));
        assert_eq!(super::codex_title(&db, id, &tp, "thread-abc").as_deref(), Some("First Codex Title"));
        // Appended rename line is picked up incrementally.
        let mut content = std::fs::read_to_string(&index).unwrap();
        content.push_str(&format!("{}\n", json!({ "id": "thread-abc", "thread_name": "Updated Codex Title", "updated_at": "2026-12-27T01:02:00Z" })));
        std::fs::write(&index, content).unwrap();
        assert_eq!(super::codex_title(&db, id, &tp, "thread-abc").as_deref(), Some("Updated Codex Title"));
        assert_eq!(super::codex_title(&db, id, &tp, "missing-thread"), None);
    }

    #[test]
    fn grok_title_reads_generated_title_and_summary_fallback_across_slash_encodings() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (grok_home, work) = (root.join("grok-home"), root.join("repo"));
        std::fs::create_dir_all(&work).unwrap();
        let encoded = crate::util::text::percent_encode(&work.to_string_lossy());
        let s1 = grok_home.join("sessions").join(&encoded).join("grok-s1");
        let s2 = grok_home.join("sessions").join(&encoded).join("grok-s2");
        std::fs::create_dir_all(&s1).unwrap();
        std::fs::create_dir_all(&s2).unwrap();
        std::fs::write(s1.join("summary.json"), json!({
            "generated_title": "Extract approval prompts",
            "session_summary": "Older summary"
        }).to_string()).unwrap();
        std::fs::write(s2.join("summary.json"), json!({
            "generated_title": "",
            "session_summary": "Fallback Grok summary"
        }).to_string()).unwrap();
        let work_fwd = crate::util::path::forward(&work);
        assert_eq!(super::grok_title_in(&grok_home, "grok-s1", &work_fwd).as_deref(), Some("Extract approval prompts"));
        assert_eq!(super::grok_title_in(&grok_home, "grok-s2", &work_fwd).as_deref(), Some("Fallback Grok summary"));
        assert_eq!(super::grok_title_in(&grok_home, "../escape", &work_fwd), None);
        let events = s1.join("events.jsonl");
        std::fs::write(&events, "").unwrap();
        assert_eq!(super::grok_title("grok-s1", "", &events.to_string_lossy()).as_deref(), Some("Extract approval prompts"));
    }

    #[test]
    fn session_start_resume_sets_reopened_for_claude_and_codex_only() {
        let resume = json!({ "hook_event_name": "SessionStart", "source": "resume", "session_id": "s-1" });
        let startup = json!({ "hook_event_name": "SessionStart", "source": "startup", "session_id": "s-1" });
        assert!(super::told("claude", &resume).reopened);
        assert!(super::told("codex", &resume).reopened);
        assert!(!super::told("claude", &startup).reopened);
        assert!(!super::told("codex", &startup).reopened);
        assert!(!super::told("grok", &resume).reopened);
        assert!(!super::told("antigravity", &resume).reopened);
    }
}
