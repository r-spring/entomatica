//! Every agent a task's session started, at every depth, for every provider: the tree of them,
//! and all that each one was told, said, thought, ran and got back.
//!
//! Reads provider-written files read-only without hooks, locks, or provider DB access:
//! - Claude: `<session>/subagents/**/agent-<id>.jsonl` + `agent-<id>.meta.json` + `workflows/<run>/journal.jsonl`.
//! - Codex: rollout files under `sessions/<day>/` or `archived_sessions/`, first line naming parent thread.
//! - Grok: `<session>/subagents/<id>/meta.json` and child session folders.
//! - Antigravity: `.system_generated/subagents/*.json`, `.system_generated/swarm/members.json`,
//!   and conversation records naming spawned child conversations.
//! - Provider programs run as a plain command, by a session or an agent: see `cli_runs.rs`.
//!
//! Runs on a dedicated thread (`watch`), reading incrementally and sampling head+tail on large records.
use crate::board::{Board, Snapshot};
use crate::transcripts::{parse_iso8601_secs, ProviderKind};
use crate::util::text::clip_chars;
use crate::util::time::now_u64;
use crate::cli_runs::{Run, Runs};
use crate::{agy, history, home, session};
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const WHOLE_LIVE: u64 = 8 << 20; const WHOLE: u64 = 1 << 20;
const HEAD: u64 = 256 << 10; const TAIL: u64 = 256 << 10; const MOST_TAIL: u64 = 32 << 20;
const AGY_SPAWN_SCAN_CAP: u64 = 16 << 20;
const ROLLOUT_LIST_TTL: Duration = Duration::from_secs(5);
const ROLLOUT_HEADS_CAP: usize = 8192;
const MOST_LINE: usize = 64 << 20; const READ_BUF_SIZE: usize = 64 << 10;
pub(crate) const QUIET: u64 = 15 * 60; const MOST_AGENTS: usize = 4000; const MOST_DEPTH: usize = 6;
const CLIP: usize = 4000; const PAGE: usize = 80; const MOST_OPEN: usize = 8;
const LEAD: [&str; 8] = ["command", "CommandLine", "file_path", "TargetFile", "pattern", "query", "url", "description"];
thread_local! { static READ_BUF: RefCell<Vec<u8>> = RefCell::new(vec![0u8; READ_BUF_SIZE]); }

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum State { #[default] Running, Quiet, Completed, Failed, Interrupted }

impl State {
    fn word(self) -> &'static str {
        match self { State::Running => "running", State::Quiet => "quiet", State::Completed => "completed", State::Failed => "failed", State::Interrupted => "interrupted" }
    }
}

/// One thing in an agent's record (`prompt`, `text`, `thinking`, `tool`, `result`, `note`).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Entry {
    pub at: Option<u64>, pub kind: &'static str, pub name: String,
    pub text: String, pub call: String, pub error: bool,
}

#[derive(Clone, PartialEq, Serialize)]
struct AgentView {
    id: String, parent: Option<String>, group: bool, provider: &'static str, role: String, title: String,
    model: Option<String>, effort: Option<String>, state: &'static str, doing: String, steps: Option<u32>,
    started: Option<u64>, updated: Option<u64>, ended: Option<u64>, record: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")] cli: bool,
    #[serde(skip_serializing_if = "Option::is_none")] depth: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")] task: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")] swarm_phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] swarm_role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] swarm_task: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] wake_mode: Option<String>,
}

#[derive(Serialize)]
struct ShownEntry {
    o: u64, i: usize, at: Option<u64>, kind: &'static str, text: String,
    #[serde(skip_serializing_if = "String::is_empty")] name: String,
    #[serde(skip_serializing_if = "String::is_empty")] call: String,
    #[serde(skip_serializing_if = "Option::is_none")] size: Option<usize>,
    #[serde(skip_serializing_if = "std::ops::Not::not")] error: bool,
}

#[derive(Default)]
struct Line {
    entries: Vec<Entry>, end: Option<State>, model: Option<String>, effort: Option<String>,
    asked: Vec<(String, String)>, made: Option<String>, inherited: Option<u64>, parked: Option<bool>,
}

pub(crate) fn word<'a>(value: &'a Value, key: &str) -> &'a str { value.get(key).and_then(Value::as_str).unwrap_or_default().trim() }
pub(crate) fn first_line(text: &str, most: usize) -> String { clip_chars(text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default(), most) }
pub(crate) fn time(value: &Value) -> Option<u64> { ["timestamp", "created_at", "ts"].iter().find_map(|k| moment(value.get(*k)?)) }
fn moment(value: &Value) -> Option<u64> {
    match value {
        Value::String(text) => parse_iso8601_secs(text),
        Value::Number(n) => n.as_u64().map(|n| if n >= 10_000_000_000 { n / 1000 } else { n }),
        _ => None,
    }
}

pub(crate) fn words(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts.iter().filter_map(|part| match part {
            Value::String(text) => Some(text.clone()),
            Value::Object(_) => match word(part, "type") {
                "image" | "input_image" => Some("[picture]".to_owned()),
                "tool_reference" => Some(word(part, "tool_name").to_owned()),
                _ => part.get("text").or_else(|| part.get("content")).and_then(Value::as_str).map(str::to_owned),
            },
            _ => None,
        }).collect::<Vec<_>>().join("\n"),
        Value::Null => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

fn given(input: &Value) -> String {
    let show = |v: &Value| match v { Value::String(s) => s.clone(), o => serde_json::to_string_pretty(o).unwrap_or_default() };
    match input {
        Value::Object(map) if map.len() == 1 => map.values().next().map(show).unwrap_or_default(),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by_key(|k| LEAD.iter().position(|l| l == k).unwrap_or(LEAD.len()));
            keys.iter().map(|k| format!("{k}: {}", show(&map[*k]))).collect::<Vec<_>>().join("\n")
        }
        Value::Null => String::new(),
        other => show(other),
    }
}

pub(crate) fn arguments(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok().filter(Value::is_object).unwrap_or_else(|| Value::String(s.clone())),
        Some(other) => other.clone(),
        None => Value::Null,
    }
}

fn entry(at: Option<u64>, kind: &'static str, text: impl Into<String>) -> Entry { Entry { at, kind, text: text.into(), ..Entry::default() } }

fn push_ne(entries: &mut Vec<Entry>, at: Option<u64>, kind: &'static str, text: String) {
    if !text.trim().is_empty() { entries.push(entry(at, kind, text)); }
}
fn tool_entry(at: Option<u64>, name: &str, call: &str, input: &Value) -> Entry {
    Entry { name: name.to_owned(), call: call.to_owned(), ..entry(at, "tool", given(input)) }
}

fn read_line(kind: ProviderKind, bytes: &[u8]) -> Line {
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else { return Line::default() };
    match kind { ProviderKind::Claude => claude_line(&v), ProviderKind::Codex => codex_line(&v), ProviderKind::Grok => grok_line(&v), ProviderKind::Antigravity => agy_line(&v) }
}

fn claude_line(v: &Value) -> Line {
    let (mut line, kind, at, msg) = (Line::default(), word(v, "type"), time(v), &v["message"]);
    if kind == "system" && word(v, "subtype") == "compact_boundary" { line.entries.push(entry(at, "note", "Its context was compacted")); }
    if !matches!(kind, "user" | "assistant") { return line; }
    let single;
    let parts: &[Value] = match &msg["content"] { Value::Array(p) => p, Value::String(t) => { single = [json!({ "type": "text", "text": t })]; &single } _ => &[] };
    if kind == "user" {
        for part in parts {
            if word(part, "type") == "tool_result" {
                line.entries.push(Entry { call: word(part, "tool_use_id").to_owned(), error: part["is_error"] == true, ..entry(at, "result", words(&part["content"])) });
                continue;
            }
            let text = words(&json!([part]));
            if text.trim_start().starts_with("[Request interrupted") { line.entries.push(entry(at, "note", text)); line.end = Some(State::Interrupted); }
            else if v["isMeta"] == true { line.entries.push(entry(at, "note", text)); }
            else { push_ne(&mut line.entries, at, "prompt", text); }
        }
        return line;
    }
    let model = word(msg, "model");
    if !model.is_empty() && model != "<synthetic>" { line.model = Some(model.to_owned()); }
    for part in parts {
        match word(part, "type") {
            "text" => line.entries.push(entry(at, "text", word(part, "text"))),
            "thinking" => line.entries.push(entry(at, "thinking", word(part, "thinking"))),
            "tool_use" | "server_tool_use" => {
                let name = word(part, "name");
                line.entries.push(tool_entry(at, name, word(part, "id"), &part["input"]));
                if matches!(name, "SubagentHandback" | "StructuredOutput") { line.end = Some(State::Completed); }
            }
            _ => {}
        }
    }
    if v["isApiErrorMessage"] == true { line.end = Some(State::Failed); line.entries.iter_mut().for_each(|e| e.error = true); }
    else if matches!(word(msg, "stop_reason"), "end_turn" | "stop_sequence") { line.end = Some(State::Completed); }
    else if word(msg, "stop_reason") == "refusal" { line.end = Some(State::Failed); }
    line
}

fn codex_line(v: &Value) -> Line {
    let (mut line, at, p) = (Line::default(), time(v), &v["payload"]);
    match (word(v, "type"), word(p, "type")) {
        ("session_meta", _) => line.inherited = p["subagent_history_start_ordinal"].as_u64(),
        ("turn_context", _) => {
            line.model = p["model"].as_str().map(str::to_owned);
            line.effort = p["effort"].as_str().or_else(|| p["reasoning_effort"].as_str()).map(str::to_owned);
        }
        ("compacted", _) => line.entries.push(entry(at, "note", "Its context was compacted")),
        ("event_msg", "task_complete") => {
            let err = word(&p["error"], "message");
            if err.is_empty() { line.end = Some(State::Completed); }
            else { line.entries.push(Entry { error: true, ..entry(at, "note", err) }); line.end = Some(State::Failed); }
        }
        ("event_msg", "turn_aborted") => { line.entries.push(entry(at, "note", "Its turn was interrupted")); line.end = Some(State::Interrupted); }
        ("event_msg", "error") => line.entries.push(Entry { error: true, ..entry(at, "note", word(p, "message")) }),
        ("event_msg", "item_completed") if word(&p["item"], "type") == "CommandExecution" => {
            let cmd = match &p["item"]["command"] { Value::Array(l) => l.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "), o => words(o) };
            if !cmd.is_empty() { line.entries.push(entry(at, "ran", cmd)); }
        }
        ("response_item", "message") => {
            let text = words(&p["content"]);
            match word(p, "role") {
                "assistant" => line.entries.push(entry(at, "text", text)),
                "user" if !text.starts_with("# AGENTS.md instructions") && !text.trim_start().starts_with("<environment_context>") => line.entries.push(entry(at, "prompt", text)),
                _ => {}
            }
        }
        ("response_item", "agent_message") => {
            let mut text = words(&p["content"]);
            if p["content"].as_array().into_iter().flatten().any(|c| word(c, "type") == "encrypted_content") {
                if !text.is_empty() { text.push('\n'); }
                text.push_str("(Codex keeps the words of this message encrypted, so only it can read them.)");
            }
            line.entries.push(Entry { name: word(p, "author").to_owned(), ..entry(at, "prompt", text) });
        }
        ("response_item", "reasoning") => push_ne(&mut line.entries, at, "thinking", words(&p["summary"])),
        ("response_item", "function_call" | "custom_tool_call" | "local_shell_call" | "web_search_call" | "tool_search_call") => {
            let input = arguments(["arguments", "input", "action"].iter().find_map(|k| p.get(*k)));
            let name = if word(p, "name").is_empty() { word(p, "type").trim_end_matches("_call") } else { word(p, "name") };
            line.entries.push(tool_entry(at, name, word(p, "call_id"), &input));
        }
        ("response_item", "function_call_output" | "custom_tool_call_output") => {
            let text = match &p["output"] { Value::Object(m) if m.contains_key("content") => words(&m["content"]), o => words(o) };
            line.entries.push(Entry { call: word(p, "call_id").to_owned(), ..entry(at, "result", text) });
        }
        _ => {}
    }
    line
}

fn without(text: &str, tag: &str) -> String {
    let ((open, close), mut out, mut rest) = ((format!("<{tag}>"), format!("</{tag}>")), String::new(), text);
    while let Some(start) = rest.find(&open) {
        out.push_str(&rest[..start]);
        match rest[start..].find(&close) { Some(end) => rest = &rest[start + end + close.len()..], None => return out }
    }
    out.push_str(rest);
    out
}

fn grok_line(v: &Value) -> Line {
    let (mut line, at) = (Line::default(), time(v));
    match word(v, "type") {
        "user" => push_ne(&mut line.entries, at, "prompt", without(&words(&v["content"]), "system-reminder").replace("<user_query>", "").replace("</user_query>", "").trim().to_owned()),
        "reasoning" => push_ne(&mut line.entries, at, "thinking", words(&v["summary"])),
        "assistant" => {
            push_ne(&mut line.entries, at, "text", words(&v["content"]));
            let calls = v["tool_calls"].as_array().map(Vec::as_slice).unwrap_or_default();
            for c in calls { line.entries.push(tool_entry(at, word(c, "name"), word(c, "id"), &arguments(c.get("arguments")))); }
            if calls.is_empty() { line.end = Some(State::Completed); }
            (line.model, line.effort) = (v["model_id"].as_str().map(str::to_owned), v["reasoning_effort"].as_str().map(str::to_owned));
        }
        "tool_result" => line.entries.push(Entry { call: word(v, "tool_call_id").to_owned(), ..entry(at, "result", words(&v["content"])) }),
        _ => {}
    }
    line
}

fn agy_line(v: &Value) -> Line {
    let mut line = Line { model: v["model"].as_str().map(str::to_owned), ..Line::default() };
    let (at, content, calls) = (time(v), words(&v["content"]), v["tool_calls"].as_array().map(Vec::as_slice).unwrap_or_default());
    match word(v, "type") {
        "USER_INPUT" => line.entries.push(entry(at, "prompt", content)),
        "SYSTEM_MESSAGE" => match content.split_once(" content=") {
            Some((head, said)) if head.contains("[Message]") => line.entries.push(entry(at, "prompt", said.replace("</SYSTEM_MESSAGE>", "").trim())),
            _ => line.entries.push(entry(at, "note", content)),
        },
        "PLANNER_RESPONSE" => {
            if !word(v, "thinking").is_empty() { line.entries.push(entry(at, "thinking", word(v, "thinking"))); }
            push_ne(&mut line.entries, at, "text", content);
            for call in calls {
                let name = if word(call, "name").is_empty() { word(&call["function"], "name") } else { word(call, "name") };
                let mut input = arguments(["args", "input", "arguments"].iter().find_map(|k| call.get(*k)));
                if let Some(map) = input.as_object_mut() {
                    for val in map.values_mut() { if let Value::String(s) = val { *s = serde_json::from_str::<String>(s.trim()).unwrap_or_else(|_| s.trim().to_owned()); } }
                }
                if name == "invoke_subagent" {
                    let title = Some(word(&input, "Role")).filter(|r| !r.is_empty()).unwrap_or_else(|| word(&input, "Prompt"));
                    line.asked.push((word(&input, "TypeName").to_owned(), first_line(title, 120)));
                } else if name == "swarm_wait" {
                    line.parked = Some(true);
                }
                line.entries.push(tool_entry(at, name, "", &input));
            }
            if word(v, "status").starts_with("CANCEL") { line.end = Some(State::Interrupted); }
            else if calls.is_empty() { line.end = Some(State::Completed); }
        }
        "ERROR_MESSAGE" => {
            let said = words(&v["error"]);
            line.entries.push(Entry { error: true, ..entry(at, "note", if said.is_empty() { content } else { said }) });
            line.end = Some(State::Failed);
        }
        "CHECKPOINT" => line.entries.push(entry(at, "note", "Its context was compacted")),
        _ if word(v, "source") == "MODEL" => {
            let mut body = content.as_str();
            while let Some((_, rest)) = body.split_once('\n').filter(|(h, _)| h.starts_with("Created At:") || h.starts_with("Completed At:")) { body = rest; }
            if let Some(rest) = body.strip_prefix("Created the following subagent") {
                line.made = rest.split_once("\"conversationId\"").and_then(|(_, a)| a.split('"').nth(1)).map(str::to_owned);
            } else if body.starts_with("Waiting for a message") {
                line.parked = Some(true);
            }
            line.entries.push(Entry { error: word(v, "status") == "ERROR", ..entry(at, "result", body) });
        }
        _ => {}
    }
    line
}

// ---------------------------------------------------------------------------------------------
// Reading a record (reusable 64 KiB buffer)

pub(crate) fn lines(file: &mut File, from: u64, to: u64, mut each: impl FnMut(u64, &[u8]) -> bool) -> std::io::Result<u64> {
    let mut run = |chunk: &mut [u8]| -> std::io::Result<u64> {
        file.seek(SeekFrom::Start(from))?;
        let (mut kept, mut begins, mut at) = (Vec::new(), from, from);
        while at < to {
            let max = usize::try_from(to - at).unwrap_or(usize::MAX).min(chunk.len());
            let n = file.read(&mut chunk[..max])?;
            if n == 0 { break; }
            let mut bytes = &chunk[..n];
            while let Some(end) = bytes.iter().position(|b| *b == b'\n') {
                let go = if kept.is_empty() { each(begins, &bytes[..end]) } else {
                    if kept.len() + end <= MOST_LINE { kept.extend_from_slice(&bytes[..end]); }
                    let g = each(begins, &kept); kept.clear(); g
                };
                at += end as u64 + 1; bytes = &bytes[end + 1..]; begins = at;
                if !go { return Ok(begins); }
            }
            if kept.len() + bytes.len() <= MOST_LINE { kept.extend_from_slice(bytes); }
            at += bytes.len() as u64;
        }
        Ok(begins)
    };
    READ_BUF.with(|c| match c.try_borrow_mut() { Ok(mut b) => run(&mut b), Err(_) => run(&mut vec![0u8; READ_BUF_SIZE]) })
}

fn changed(meta: &fs::Metadata) -> Option<u64> { meta.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs()) }

struct Record {
    kind: ProviderKind, path: PathBuf, offset: u64, skip: u64, seen: u64, steps: Option<u32>, state: State,
    parked: bool, prompt: String, doing: String, model: Option<String>, effort: Option<String>, started: Option<u64>,
    updated: Option<u64>, asked: VecDeque<(String, String)>, made: Vec<(String, String, String)>,
}

impl Record {
    fn new(kind: ProviderKind, path: &Path) -> Self {
        Self { kind, path: path.to_owned(), offset: 0, skip: 0, seen: 0, steps: Some(0), state: State::Running, parked: false, prompt: String::new(), doing: String::new(), model: None, effort: None, started: None, updated: None, asked: VecDeque::new(), made: Vec::new() }
    }

    fn take(&mut self, bytes: &[u8]) {
        self.seen += 1;
        if self.skip > 0 { self.skip -= 1; return; }
        let line = read_line(self.kind, bytes);
        if let Some(n) = line.inherited.filter(|_| self.seen == 1) { self.skip = n.saturating_sub(1); }
        self.model = line.model.or(self.model.take());
        self.effort = line.effort.or(self.effort.take());
        for e in line.entries {
            self.started = self.started.or(e.at);
            self.updated = self.updated.max(e.at);
            match e.kind {
                "prompt" => { if self.prompt.is_empty() { self.prompt = first_line(&e.text, 160); } self.state = State::Running; self.parked = false; }
                "text" | "thinking" => { let s = first_line(&e.text, 160); if !s.is_empty() { self.doing = s; } self.state = State::Running; self.parked = false; }
                "tool" => {
                    self.steps = self.steps.map(|n| n.saturating_add(1));
                    let on = first_line(&e.text, 160);
                    let on = on.split_once(": ").filter(|(k, _)| LEAD.contains(k)).map_or(on.as_str(), |(_, r)| r);
                    self.doing = format!("{} {on}", e.name).trim().to_owned();
                    self.state = State::Running;
                    self.parked = e.name == "swarm_wait";
                }
                "note" if e.error => self.doing = first_line(&e.text, 160),
                _ => {}
            }
        }
        if let Some(p) = line.parked { self.parked = p; }
        if let Some(end) = line.end { self.state = end; }
        self.asked.extend(line.asked);
        if let Some(id) = line.made {
            let (role, title) = self.asked.pop_front().unwrap_or_default();
            if !self.made.iter().any(|(known, ..)| *known == id) { self.made.push((id, role, title)); }
        }
    }

    fn take_agy_spawns(&mut self, bytes: &[u8]) {
        if !crate::relay::contains(bytes, "invoke_subagent") && !crate::relay::contains(bytes, "Created the following subagent") {
            return;
        }
        let Ok(v) = serde_json::from_slice::<Value>(bytes) else { return };
        let line = agy_line(&v);
        self.asked.extend(line.asked);
        if let Some(id) = line.made {
            let (role, title) = self.asked.pop_front().unwrap_or_default();
            if !self.made.iter().any(|(known, ..)| *known == id) { self.made.push((id, role, title)); }
        }
    }

    fn advance(&mut self, whole: u64, scan_agy_spawns: bool) {
        if self.offset > 0 && fs::metadata(&self.path).is_ok_and(|m| m.len() == self.offset) { return; }
        let Ok(mut file) = File::open(&self.path) else { return };
        let Ok(meta) = file.metadata() else { return };
        let len = meta.len();
        if len < self.offset { *self = Self::new(self.kind, &self.path); }
        if len == self.offset { return; }
        if self.offset == 0 && len > whole {
            let head_end = lines(&mut file, 0, HEAD, |_, b| {
                self.take(b);
                self.kind == ProviderKind::Antigravity
                    || self.prompt.is_empty()
                    || (self.kind == ProviderKind::Codex && self.model.is_none())
            }).unwrap_or(0);
            (self.skip, self.steps) = (0, None);
            let tail_target = len.saturating_sub(TAIL);
            if self.kind == ProviderKind::Antigravity && scan_agy_spawns && tail_target > head_end {
                let scan_to = tail_target.min(head_end.saturating_add(AGY_SPAWN_SCAN_CAP));
                let _ = lines(&mut file, head_end, scan_to, |_, b| { self.take_agy_spawns(b); true });
            }
            let (mut size, mut reached_start) = (TAIL, false);
            while size <= MOST_TAIL * 2 {
                let from = len.saturating_sub(size);
                let (mut first, mut any) = (from > 0, false);
                let read = lines(&mut file, from, len, |_, b| { if !std::mem::take(&mut first) { any = true; self.take(b); } true });
                if any || from == 0 { self.offset = read.unwrap_or(0); reached_start = from == 0; break; }
                size *= 8;
            }
            if !reached_start && self.offset == 0 { self.offset = len; }
        } else if let Ok(read) = lines(&mut file, self.offset, len, |_, b| { self.take(b); true }) {
            self.offset = read;
        }
        if self.updated.is_none() || self.kind == ProviderKind::Grok { self.updated = changed(&meta); }
    }
}

// ---------------------------------------------------------------------------------------------
// Finding agents per provider

#[derive(Clone, Default, Debug)]
struct Found {
    id: String, parent: Option<String>, group: bool, role: String, title: String, model: Option<String>,
    effort: Option<String>, path: Option<PathBuf>, state: Option<State>, firm: bool,
    started: Option<u64>, ended: Option<u64>, steps: Option<u32>,
    doing: Option<String>, swarm_phase: Option<String>, swarm_role: Option<String>,
    swarm_task: Option<String>, wake_mode: Option<String>,
}

#[derive(Default)]
struct Small(HashMap<PathBuf, (Option<SystemTime>, u64, Value)>);

impl Small {
    fn get<'a>(&'a mut self, path: &Path, read: impl FnOnce(&Path) -> Value) -> &'a Value {
        static NONE: Value = Value::Null;
        let Ok(meta) = fs::metadata(path) else { return &NONE };
        let stamp = (meta.modified().ok(), meta.len());
        if !self.0.get(path).is_some_and(|(at, len, _)| (*at, *len) == stamp) { self.0.insert(path.to_owned(), (stamp.0, stamp.1, read(path))); }
        &self.0[path].2
    }
    fn json(&mut self, path: &Path) -> &Value {
        self.get(path, |p| fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null))
    }
}

fn some(text: &str) -> Option<String> { (!text.is_empty()).then(|| text.to_owned()) }
fn name_of(path: &Path) -> &str { path.file_name().and_then(|n| n.to_str()).unwrap_or_default() }
fn folder(dir: &Path) -> Vec<PathBuf> { fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect() }

fn claude_found(record: &Path, small: &mut Small) -> Vec<Found> {
    let (root, mut out) = (record.with_extension(""), Vec::new());
    let mut open = VecDeque::from([(root.join("subagents"), 0usize)]);
    while let Some((dir, depth)) = open.pop_front() {
        let run = (dir.parent().map(name_of) == Some("workflows")).then(|| name_of(&dir).to_owned());
        let journal = if run.is_some() { small.get(&dir.join("journal.jsonl"), workflow_journal).clone() } else { Value::Null };
        if let Some(run) = &run { out.push(workflow(&root, run, small)); }
        let entries = folder(&dir);
        let mut seen_dir = HashSet::new();
        for path in &entries {
            let name = name_of(path);
            if let Some(id) = name.strip_prefix("agent-").and_then(|n| n.strip_suffix(".meta.json")) {
                if out.len() >= MOST_AGENTS { return out; }
                seen_dir.insert(id.to_owned());
                let (rec, meta, noted) = (dir.join(format!("agent-{id}.jsonl")), small.json(path), &journal[id]);
                let phase = word(meta, "workflowPhase");
                let title = [word(meta, "description"), word(noted, "label")].into_iter().find(|t| !t.is_empty()).unwrap_or_default();
                let j_state = match word(noted, "state") { "result" => Some(State::Completed), "failed" => Some(State::Failed), _ => None };
                let at = |p: &Path| fs::metadata(p).ok().as_ref().and_then(changed).unwrap_or_default();
                let finished = meta["finished"] == true && at(&rec) <= at(path) + 5;
                out.push(Found {
                    id: id.to_owned(), parent: some(word(meta, "parentAgentId")).or_else(|| run.clone()),
                    role: if phase.is_empty() { word(meta, "agentType").to_owned() } else { phase.to_owned() },
                    title: title.to_owned(), model: some(word(meta, "model")), effort: some(word(meta, "effort")),
                    path: Some(rec), state: j_state.or(finished.then_some(State::Completed)), firm: j_state.is_some(), ..Found::default()
                });
            } else if depth < MOST_DEPTH && !name.contains('.') && path.is_dir() { open.push_back((path.clone(), depth + 1)); }
        }
        for path in &entries {
            let name = name_of(path);
            if let Some(id) = name.strip_prefix("agent-").and_then(|n| n.strip_suffix(".jsonl")) {
                if seen_dir.contains(id) { continue; }
                if out.len() >= MOST_AGENTS { return out; }
                let noted = &journal[id];
                let j_state = match word(noted, "state") { "result" => Some(State::Completed), "failed" => Some(State::Failed), _ => None };
                out.push(Found {
                    id: id.to_owned(), parent: run.clone(), title: word(noted, "label").to_owned(),
                    path: Some(path.clone()), state: j_state, firm: j_state.is_some(), ..Found::default()
                });
            }
        }
    }
    out
}

fn workflow_journal(path: &Path) -> Value {
    let mut agents = Map::new();
    if let Ok(mut file) = File::open(path) {
        let len = file.metadata().map(|m| m.len()).unwrap_or_default();
        let _ = lines(&mut file, 0, len, |_, b| {
            if let Ok(said) = serde_json::from_slice::<Value>(b) {
                let id = word(&said, "agentId");
                if !id.is_empty() {
                    let kept = agents.entry(id.to_owned()).or_insert_with(|| json!({}));
                    kept["state"] = json!(word(&said, "type"));
                    if !word(&said, "label").is_empty() { kept["label"] = json!(word(&said, "label")); }
                }
            }
            true
        });
    }
    Value::Object(agents)
}

fn workflow(root: &Path, run: &str, small: &mut Small) -> Found {
    let kept = root.join("workflows");
    let ended = small.get(&kept.join(format!("{run}.json")), |p| {
        let a: Value = fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        json!({ "name": a["workflowName"], "status": a["status"], "start": a["startTime"], "ms": a["durationMs"] })
    });
    let started = moment(&ended["start"]);
    let mut title = word(ended, "name").to_owned();
    if title.is_empty() {
        let end = format!("-{run}.js");
        title = folder(&kept.join("scripts")).iter().find_map(|p| name_of(p).strip_suffix(&end).map(str::to_owned)).unwrap_or_else(|| "Workflow".to_owned());
    }
    Found {
        id: run.to_owned(), group: true, role: "workflow".to_owned(), title,
        state: match word(ended, "status") { "" | "running" => None, "completed" => Some(State::Completed), "failed" | "error" => Some(State::Failed), _ => Some(State::Interrupted) },
        firm: true, started, ended: started.zip(ended["ms"].as_u64()).map(|(at, ms)| at + ms / 1000), ..Found::default()
    }
}

#[derive(Clone, Debug)]
struct Head { id: String, parent: String, role: String, title: String, path: PathBuf }
#[derive(Default)]
struct Rollouts { heads: HashMap<PathBuf, Option<Head>>, by_parent: HashMap<String, Vec<Head>>, listed: HashMap<PathBuf, (Instant, Option<SystemTime>, Vec<PathBuf>)> }

fn with_rollouts_cache<T>(f: impl FnOnce(&mut Rollouts) -> T) -> T {
    static CACHE: OnceLock<Mutex<Rollouts>> = OnceLock::new();
    let mut guard = CACHE.get_or_init(|| Mutex::new(Rollouts::default())).lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

fn rollout_id(path: &Path) -> Option<String> {
    let stem = name_of(path).strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    if let Some(id) = stem.len().checked_sub(36).and_then(|i| stem.get(i..)) {
        if id.bytes().filter(|b| *b == b'-').count() == 4 { return Some(id.to_owned()); }
    }
    let b = stem.as_bytes();
    if b.len() > 20 && b[4] == b'-' && b[7] == b'-' && b[10] == b'T' && b[19] == b'-' {
        let rest = &stem[20..];
        if !rest.is_empty() { return Some(rest.to_owned()); }
    }
    None
}
fn rollout_day(path: &Path) -> Option<&str> { name_of(path).strip_prefix("rollout-")?.get(..10) }
fn rollout_home(path: &Path) -> Option<PathBuf> { path.ancestors().find(|a| matches!(name_of(a), "sessions" | "archived_sessions"))?.parent().map(Path::to_owned) }

impl Rollouts {
    fn index_dir(&mut self, dir: PathBuf, day_range: Option<(&str, &str)>) {
        let mtime = fs::metadata(&dir).ok().and_then(|m| m.modified().ok());
        let fresh = self.listed.get(&dir).is_some_and(|(at, cached_mtime, _)| {
            at.elapsed() < ROLLOUT_LIST_TTL && (*cached_mtime == mtime || mtime.is_none())
        });
        if !fresh {
            if self.listed.len() >= 1024 { self.listed.clear(); }
            self.listed.insert(dir.clone(), (Instant::now(), mtime, folder(&dir).into_iter().filter(|p| rollout_id(p).is_some()).collect()));
        }
        let need: Vec<PathBuf> = self.listed.get(&dir).map_or_else(Vec::new, |(_, _, files)| {
            files.iter().filter(|p| {
                day_range.is_none_or(|(f, t)| rollout_day(p).is_some_and(|d| d >= f && d <= t))
                    && !self.heads.contains_key(p.as_path())
            }).cloned().collect()
        });
        for path in need { self.index_path(&path); }
    }
    fn index_path(&mut self, path: &Path) {
        if self.heads.contains_key(path) { return; }
        let (mut saw_line, mut line, Ok(mut file)) = (false, Value::Null, File::open(path)) else { return };
        if lines(&mut file, 0, 4 << 20, |_, b| {
            saw_line = true;
            if crate::relay::contains(b, "parent_thread_id") {
                line = serde_json::from_slice(b).unwrap_or(Value::Bool(false));
            }
            false
        }).is_err() || !saw_line { return; }
        let (p, spawn) = (&line["payload"], &line["payload"]["source"]["subagent"]["thread_spawn"]);
        let head = [word(p, "parent_thread_id"), word(spawn, "parent_thread_id")].into_iter().find(|t| !t.is_empty()).map(|parent| {
            let either = |k: &str| [word(p, k), word(spawn, k)].into_iter().find(|t| !t.is_empty()).unwrap_or_default().to_owned();
            let title = either("agent_path").rsplit('/').next().unwrap_or_default().replace('_', " ");
            let role = [either("agent_role"), either("agent_nickname")].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · ");
            let other = p["source"]["subagent"].as_str().or_else(|| p["source"]["subagent"]["other"].as_str());
            Head { id: word(p, "id").to_owned(), parent: parent.to_owned(), role: if role.is_empty() { other.unwrap_or("agent").to_owned() } else { role }, title, path: path.to_owned() }
        });
        if self.heads.len() >= ROLLOUT_HEADS_CAP { self.heads.clear(); self.by_parent.clear(); }
        if let Some(h) = &head {
            let kids = self.by_parent.entry(h.parent.clone()).or_default();
            if let Some(slot) = kids.iter_mut().find(|k| k.id == h.id) { *slot = h.clone(); } else { kids.push(h.clone()); }
        }
        self.heads.insert(path.to_owned(), head);
    }
    fn found(&mut self, record: &Path, live: bool) -> Vec<Found> {
        let (Some(root), Some(home), Some(from)) = (rollout_id(record), rollout_home(record), rollout_day(record)) else { return Vec::new() };
        let last = if live { now_u64() } else { fs::metadata(record).ok().as_ref().and_then(changed).unwrap_or_else(now_u64) };
        let to = history::day(last + 86_400);
        for year in folder(&home.join("sessions")) {
            for month in folder(&year) {
                let start = format!("{}-{}", name_of(&year), name_of(&month));
                if start.as_str() < from.get(..7).unwrap_or(from) || start.as_str() > to.as_str() { continue; }
                for day in folder(&month) { let d = format!("{start}-{}", name_of(&day)); if d.as_str() >= from && d.as_str() <= to.as_str() { self.index_dir(day, None); } }
            }
        }
        self.index_dir(home.join("archived_sessions"), Some((from, &to)));
        let (mut out, mut open, mut seen) = (Vec::new(), VecDeque::from([root.clone()]), HashSet::from([root.clone()]));
        while let Some(parent) = open.pop_front() {
            for h in self.by_parent.get(&parent).into_iter().flatten() {
                if out.len() >= MOST_AGENTS || !seen.insert(h.id.clone()) { continue; }
                open.push_back(h.id.clone());
                out.push(Found { id: h.id.clone(), parent: (parent != root).then(|| parent.clone()), role: h.role.clone(), title: h.title.clone(), path: Some(h.path.clone()), ..Found::default() });
            }
        }
        out
    }
}

fn grok_found(record: &Path, small: &mut Small) -> Vec<Found> {
    let Some(session) = (if record.is_dir() { Some(record) } else { record.parent() }) else { return Vec::new() };
    let Some(sessions) = session.parent().and_then(Path::parent) else { return Vec::new() };
    let mut session_buckets: Option<Vec<PathBuf>> = None;
    let (mut out, mut seen, mut open) = (Vec::new(), HashSet::new(), VecDeque::from([(session.to_owned(), None::<String>)]));
    while let Some((dir, parent)) = open.pop_front() {
        for own in folder(&dir.join("subagents")) {
            let meta = small.json(&own.join("meta.json"));
            let id = some(word(meta, "child_session_id")).or_else(|| some(word(meta, "subagent_id"))).unwrap_or_else(|| name_of(&own).to_owned());
            if out.len() >= MOST_AGENTS || !seen.insert(id.clone()) { continue; }
            let state = match word(meta, "status") { "completed" => Some(State::Completed), "failed" | "error" => Some(State::Failed), "cancelled" | "canceled" | "interrupted" | "killed" => Some(State::Interrupted), _ => None };
            let mut found = Found {
                id: id.clone(), parent: parent.clone(), role: word(meta, "subagent_type").to_owned(), title: word(meta, "description").to_owned(),
                model: some(word(meta, "effective_model_id")), state, firm: true, started: moment(&meta["started_at"]), ended: moment(&meta["completed_at"]),
                steps: meta["tool_calls"].as_u64().and_then(|n| u32::try_from(n).ok()), ..Found::default()
            };
            let beside = dir.parent().map(|d| d.join(&id)).filter(|d| d.is_dir());
            if let Some(child) = beside.or_else(|| {
                session_buckets.get_or_insert_with(|| folder(sessions)).iter().map(|d| d.join(&id)).find(|d| d.is_dir())
            }) {
                found.path = Some(child.join("chat_history.jsonl"));
                open.push_back((child, Some(id)));
            }
            out.push(found);
        }
    }
    out
}

#[derive(Clone, PartialEq, Debug)]
pub struct Source { pub task: u32, pub kind: ProviderKind, pub path: PathBuf, pub live: bool, pub procs: PathBuf }
struct Tree { source: Source, records: HashMap<String, Record>, runs: HashMap<String, Runs>, procs: crate::procs::Reader, unnamed: Vec<Run>, back: u64, small: Small, sent: BTreeMap<String, AgentView>, read: bool }

fn agy_store_and_conv(path: &Path) -> Option<(PathBuf, String)> {
    let sys_dir = path.ancestors().nth(2)?;
    if name_of(sys_dir) != ".system_generated" { return None; }
    let conv_dir = sys_dir.parent()?;
    let brain = conv_dir.ancestors().skip(1).take(6).find(|a| name_of(a) == "brain")?;
    let store = brain.parent()?.to_path_buf();
    let rel = conv_dir.strip_prefix(brain).ok()?;
    let parts: Vec<&str> = rel.components().filter_map(|c| c.as_os_str().to_str()).collect();
    if parts.is_empty() { return None; }
    Some((store, parts.join("/")))
}

fn agy_transcript_path(store: &Path, cid: &str) -> Option<PathBuf> {
    crate::agy_swarm::brain_dir(store, cid)
        .map(|d| d.join(".system_generated").join("logs").join("transcript.jsonl"))
}

fn agy_title_role(member: Option<&crate::agy_swarm::SwarmMemberInfo>, type_name: &str, desc_role: &str, fb_role: &str, fb_title: &str) -> (String, String) {
    if let Some(m) = member {
        let role = if !type_name.is_empty() && type_name != "worker" { type_name } else { "swarm" };
        return (role.to_owned(), m.name.clone());
    }
    if let Some(inner) = desc_role.strip_prefix("Swarm Worker (").and_then(|s| s.strip_suffix(')')).filter(|s| !s.is_empty()) {
        return ("swarm".to_owned(), inner.to_owned());
    }
    let role = [type_name, fb_role].into_iter().find(|s| !s.is_empty()).unwrap_or_default().to_owned();
    let title = [desc_role, fb_title].into_iter().find(|s| !s.is_empty()).unwrap_or_default().to_owned();
    (role, title)
}

fn agy_swarm_member_state(info: &crate::agy_swarm::SwarmMemberInfo, rec: Option<&Record>, sub_killed: bool, db_killed: bool) -> (State, bool, String) {
    if sub_killed || db_killed || info.killed || info.phase == "killed" || info.phase == "stopped" {
        let phase = if info.phase == "stopped" && !info.killed && !sub_killed && !db_killed { "stopped" } else { "killed" };
        let state = if info.done {
            State::Completed
        } else if let Some(r) = rec.filter(|r| matches!(r.state, State::Completed | State::Failed)) {
            r.state
        } else if rec.is_some_and(|r| r.parked) {
            State::Completed
        } else {
            State::Interrupted
        };
        return (state, true, phase.to_owned());
    }
    match info.phase.as_str() {
        "working" => (State::Running, true, "working".to_owned()),
        "error" | "quota" => (State::Failed, true, info.phase.clone()),
        "stuck" => (State::Quiet, true, "stuck".to_owned()),
        "waiting" => (State::Quiet, true, "waiting".to_owned()),
        "done" => (State::Completed, true, "done".to_owned()),
        other => (State::Quiet, false, other.to_owned()),
    }
}

fn agy_non_swarm_state(rec: Option<&Record>, sub_killed: bool) -> (Option<State>, bool) {
    let rec_state = rec.map_or(State::Running, |r| r.state);
    let parked = rec.is_some_and(|r| r.parked);
    if sub_killed {
        let s = if matches!(rec_state, State::Completed | State::Failed) { rec_state } else if parked { State::Completed } else { State::Interrupted };
        return (Some(s), true);
    }
    (None, false)
}

fn created_secs(path: &Path) -> Option<u64> {
    let meta = fs::metadata(path).ok()?;
    meta.created().ok().or_else(|| meta.modified().ok())?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

impl Tree {
    fn new(source: Source) -> Self { Self { source, records: HashMap::new(), runs: HashMap::new(), procs: Default::default(), unnamed: Vec::new(), back: crate::cli_runs::MOST_READ, small: Small::default(), sent: BTreeMap::new(), read: false } }
    fn agy_found(&mut self, whole: u64) -> Vec<Found> {
        let Some((store, root_conv)) = agy_store_and_conv(&self.source.path) else { return Vec::new() };
        let (db_children, db_status) = crate::discover::agy_summary_index_for(&store);
        let mut swarm: HashMap<String, crate::agy_swarm::SwarmMemberInfo> = HashMap::new();
        let mut swarm_owner: HashMap<String, (String, usize)> = HashMap::new();
        let mut scanned_swarms: HashSet<String> = HashSet::new();
        let (mut out, mut seen, mut open) = (Vec::new(), HashSet::new(), VecDeque::from([(String::new(), self.source.path.clone(), 0usize)]));
        if !root_conv.is_empty() { seen.insert(root_conv.clone()); }
        let mut meta_of: HashMap<String, (bool, Option<u64>)> = HashMap::new();
        let mut db_info: HashMap<String, (bool, bool, bool)> = HashMap::new();
        let load_node_swarm = |conv_id: &str, owner_id: &str, depth: usize,
                                   swarm: &mut HashMap<String, crate::agy_swarm::SwarmMemberInfo>,
                                   swarm_owner: &mut HashMap<String, (String, usize)>,
                                   scanned_swarms: &mut HashSet<String>| -> Vec<crate::agy_swarm::SwarmMemberInfo> {
            if conv_id.is_empty() || !scanned_swarms.insert(conv_id.to_owned()) { return Vec::new(); }
            let Some(detail) = crate::agy_swarm::load_detail(&store, conv_id, 0) else { return Vec::new() };
            let mut added = Vec::new();
            for m in detail.members {
                if m.conversation_id.is_empty() || m.conversation_id == conv_id || m.role == "coordinator" { continue; }
                let cid = m.conversation_id.clone();
                swarm.entry(cid.clone()).or_insert_with(|| m.clone());
                swarm_owner.entry(cid).or_insert_with(|| (owner_id.to_owned(), depth));
                added.push(m);
            }
            added
        };
        while let Some((id, path, depth)) = open.pop_front() {
            let can_spawn = depth < MOST_DEPTH;
            let node_conv = if id.is_empty() { root_conv.as_str() } else { id.as_str() };
            if can_spawn {
                let _ = load_node_swarm(node_conv, &id, depth, &mut swarm, &mut swarm_owner, &mut scanned_swarms);
            }
            let made = {
                let rec = self.records.entry(id.clone()).or_insert_with(|| Record::new(ProviderKind::Antigravity, &path));
                rec.advance(whole, can_spawn);
                if can_spawn { rec.made.clone() } else { Vec::new() }
            };
            if !can_spawn { continue; }
            let made_map: HashMap<&str, (&str, &str)> = made.iter().map(|(c, r, t)| (c.as_str(), (r.as_str(), t.as_str()))).collect();
            if let Some(sys_dir) = path.ancestors().nth(2) {
                let mut sub_files = folder(&sys_dir.join("subagents"));
                sub_files.sort();
                for sub_path in sub_files {
                    if sub_path.extension().and_then(|e| e.to_str()) != Some("json") { continue; }
                    let (cid, type_name, desc_role, sub_killed) = {
                        let j = self.small.json(&sub_path);
                        let cid = some(word(j, "conversationId"))
                            .or_else(|| sub_path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).map(str::to_owned))
                            .unwrap_or_default();
                        let desc = &j["subagentDescriptor"];
                        (cid, word(desc, "typeName").to_owned(), word(desc, "role").to_owned(), word(j, "state") == "SUBAGENT_STATE_KILLED")
                    };
                    if cid.is_empty() || out.len() >= MOST_AGENTS || !seen.insert(cid.clone()) { continue; }
                    let child_path = agy_transcript_path(&store, &cid).filter(|p| p.is_file());
                    let member = swarm.get(&cid);
                    let member_model = member.and_then(|m| m.model.clone());
                    let (fb_role, fb_title) = made_map.get(cid.as_str()).copied().unwrap_or(("", ""));
                    let (role, title) = agy_title_role(member, &type_name, &desc_role, fb_role, fb_title);
                    meta_of.insert(cid.clone(), (sub_killed, created_secs(&sub_path)));
                    if let Some(cp) = &child_path {
                        open.push_back((cid.clone(), cp.clone(), depth + 1));
                    } else if depth + 1 < MOST_DEPTH {
                        let _ = load_node_swarm(&cid, &cid, depth + 1, &mut swarm, &mut swarm_owner, &mut scanned_swarms);
                    }
                    out.push(Found {
                        id: cid, parent: some(&id), role, title, model: member_model,
                        path: child_path, ..Found::default()
                    });
                }
            }
            for (child, fb_role, fb_title) in &made {
                if out.len() >= MOST_AGENTS || !seen.insert(child.clone()) { continue; }
                let child_path = agy_transcript_path(&store, child).filter(|p| p.is_file());
                let member = swarm.get(child);
                let member_model = member.and_then(|m| m.model.clone());
                let (role, title) = agy_title_role(member, "", "", fb_role, fb_title);
                if let Some(cp) = &child_path {
                    open.push_back((child.clone(), cp.clone(), depth + 1));
                } else if depth + 1 < MOST_DEPTH {
                    let _ = load_node_swarm(child, child, depth + 1, &mut swarm, &mut swarm_owner, &mut scanned_swarms);
                }
                out.push(Found {
                    id: child.clone(), parent: some(&id), role, title, model: member_model,
                    path: child_path, ..Found::default()
                });
            }
            if let Some(kids) = db_children.get(node_conv) {
                for kid in kids {
                    db_info.insert(kid.id.clone(), (kid.busy, kid.waiting, kid.killed));
                    if out.len() >= MOST_AGENTS || !seen.insert(kid.id.clone()) { continue; }
                    let child_path = agy_transcript_path(&store, &kid.id).filter(|p| p.is_file());
                    let member = swarm.get(&kid.id);
                    let member_model = member.and_then(|m| m.model.clone());
                    let (fb_role, fb_title) = made_map.get(kid.id.as_str()).copied().unwrap_or(("", ""));
                    let db_title = kid.title.as_deref().unwrap_or("");
                    let (role, title) = agy_title_role(member, "", db_title, fb_role, fb_title);
                    if let Some(cp) = &child_path {
                        open.push_back((kid.id.clone(), cp.clone(), depth + 1));
                    } else if depth + 1 < MOST_DEPTH {
                        let _ = load_node_swarm(&kid.id, &kid.id, depth + 1, &mut swarm, &mut swarm_owner, &mut scanned_swarms);
                    }
                    out.push(Found {
                        id: kid.id.clone(), parent: some(&id), role: if role.is_empty() { "subagent".to_owned() } else { role },
                        title, model: member_model,
                        path: child_path, ..Found::default()
                    });
                }
            }
        }
        // Attach any swarm members not already discovered via subagents/, invoke_subagent, or SQLite edges,
        // and recurse into any nested swarm/ directory they own (cycle-guarded).
        let mut extra_queue: VecDeque<(String, crate::agy_swarm::SwarmMemberInfo)> = {
            let mut extra: Vec<(String, crate::agy_swarm::SwarmMemberInfo)> = swarm.iter()
                .filter(|(cid, _)| !seen.contains(cid.as_str()))
                .map(|(cid, m)| (cid.clone(), m.clone()))
                .collect();
            extra.sort_by(|a, b| a.1.name.cmp(&b.1.name).then_with(|| a.0.cmp(&b.0)));
            extra.into_iter().collect()
        };
        while let Some((cid, m)) = extra_queue.pop_front() {
            if out.len() >= MOST_AGENTS || !seen.insert(cid.clone()) { continue; }
            let child_path = agy_transcript_path(&store, &cid).filter(|p| p.is_file());
            let (owner, owner_depth) = swarm_owner.get(&cid).cloned().unwrap_or_default();
            if let Some(cp) = &child_path {
                let rec = self.records.entry(cid.clone()).or_insert_with(|| Record::new(ProviderKind::Antigravity, cp));
                rec.advance(whole, false);
            }
            if owner_depth + 1 < MOST_DEPTH {
                let mut nested = load_node_swarm(&cid, &cid, owner_depth + 1, &mut swarm, &mut swarm_owner, &mut scanned_swarms);
                nested.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.conversation_id.cmp(&b.conversation_id)));
                for nm in nested {
                    if !seen.contains(&nm.conversation_id) {
                        extra_queue.push_back((nm.conversation_id.clone(), nm));
                    }
                }
            }
            out.push(Found {
                id: cid, parent: some(&owner), role: "swarm".to_owned(), title: m.name,
                model: m.model, path: child_path, ..Found::default()
            });
        }
        for f in &mut out {
            let rec = self.records.get(&f.id);
            let (sub_killed, sub_created) = meta_of.get(&f.id).copied().unwrap_or((false, None));
            let (db_busy, db_waiting, db_killed) = db_info.get(&f.id).copied()
                .or_else(|| db_status.get(&f.id).map(|k| (k.busy, k.waiting, k.killed)))
                .unwrap_or((false, false, false));
            if let Some(info) = swarm.get(&f.id) {
                let (mut state, mut firm, mut phase) = agy_swarm_member_state(info, rec, sub_killed, db_killed);
                if !db_killed
                    && !sub_killed
                    && !info.killed
                    && !matches!(phase.as_str(), "killed" | "stopped" | "error" | "quota" | "stuck")
                    && phase == "waiting"
                    && (db_busy || db_waiting)
                    && self.source.live
                {
                    state = State::Running;
                    firm = true;
                    phase = "working".to_owned();
                }
                f.state = Some(state);
                f.firm = firm;
                f.swarm_phase = Some(phase);
                f.swarm_role = Some(info.role.clone());
                f.swarm_task = info.task.clone();
                f.wake_mode = info.wake_mode.clone();
                f.doing = info.doing.clone().or_else(|| info.attention.clone());
                if f.model.is_none() { f.model = info.model.clone(); }
            } else {
                let (mut state, mut firm) = agy_non_swarm_state(rec, sub_killed || db_killed);
                if !db_killed && !sub_killed && (db_busy || db_waiting) && self.source.live {
                    state = Some(State::Running);
                    firm = true;
                }
                f.state = state;
                f.firm = firm;
            }
            if rec.and_then(|r| r.started).is_none() { f.started = sub_created; }
        }
        out
    }
    fn look(&mut self, rollouts: &mut Rollouts) -> BTreeMap<String, AgentView> {
        let (kind, live, whole) = (self.source.kind, self.source.live, if self.source.live { WHOLE_LIVE } else { WHOLE });
        let found = match kind {
            ProviderKind::Claude => claude_found(&self.source.path, &mut self.small),
            ProviderKind::Codex => rollouts.found(&self.source.path, live),
            ProviderKind::Grok => grok_found(&self.source.path, &mut self.small),
            ProviderKind::Antigravity => self.agy_found(whole),
        };
        self.read = true;
        let known: HashSet<&str> = found.iter().map(|f| f.id.as_str()).collect();
        let mut states: HashMap<String, State> = HashMap::with_capacity(found.len());
        for f in found.iter().filter(|f| !f.group) {
            let mut state = f.state.filter(|_| f.firm);
            if let Some(path) = &f.path {
                let rec = self.records.entry(f.id.clone()).or_insert_with(|| Record::new(kind, path));
                rec.path.clone_from(path);
                rec.advance(whole, false);
                state = state.or_else(|| f.state.filter(|_| rec.state == State::Running)).or(Some(rec.state));
            }
            states.insert(f.id.clone(), state.unwrap_or_default());
        }
        if !live { states.values_mut().filter(|s| **s == State::Running).for_each(|s| *s = State::Interrupted); }
        let parents: HashMap<&str, &str> = found.iter().filter_map(|f| Some((f.id.as_str(), f.parent.as_deref()?))).collect();
        // What the session ran is read from its own record; what an agent ran, from the agent's.
        let owners: Vec<(String, PathBuf)> = std::iter::once((String::new(), self.source.path.clone()))
            .chain(found.iter().filter_map(|f| Some((f.id.clone(), f.path.clone()?)))).collect();
        self.runs.retain(|id, _| id.is_empty() || known.contains(id.as_str()));
        for (id, path) in &owners { self.runs.entry(id.clone()).or_default().advance(kind, path, if id.is_empty() { self.back } else { whole }); }
        let now = now_u64();
        // A provider's program that a script started is named in no record, but it was seen to run.
        if self.procs.advance(&self.source.procs) {
            self.procs.news();
            let named: Vec<&Run> = self.runs.values().flat_map(|r| &r.list).collect();
            self.unnamed = self.procs.asking().filter(|p| !named.iter().any(|r| crate::procs::same_run(p, r.asked.provider, r.started, r.ended))).filter_map(Run::seen).collect();
        }
        let mut ran: Vec<(&str, &Run, State)> = self.unnamed.iter().map(|r| ("", r, r.state)).collect();
        for (owner, _) in &owners {
            let going = live && states.get(owner).is_none_or(|s| matches!(s, State::Running | State::Quiet));
            for run in &self.runs[owner].list { ran.push((owner.as_str(), run, run.now(live, going, now))); }
        }
        let firm_running: HashSet<&str> = found.iter().filter(|f| f.firm && f.state == Some(State::Running)).map(|f| f.id.as_str()).collect();
        let fresh: Vec<&str> = states.iter().filter(|(id, s)| **s == State::Running && (firm_running.contains(id.as_str()) || self.records.get(id.as_str()).and_then(|r| r.updated).is_none_or(|at| now.saturating_sub(at) < QUIET))).map(|(id, _)| id.as_str())
            .chain(ran.iter().filter(|(o, _, s)| !o.is_empty() && *s == State::Running).map(|(o, ..)| *o)).collect();
        let mut working: HashSet<&str> = fresh.iter().copied().collect();
        for mut at in fresh { while let Some(&p) = parents.get(at) { if !working.insert(p) { break; } at = p; } }
        let prov = match kind { ProviderKind::Claude => "claude", ProviderKind::Codex => "codex", ProviderKind::Grok => "grok", ProviderKind::Antigravity => "antigravity" };
        let clis = ran.iter().map(|(owner, run, state)| {
            let done = !matches!(state, State::Running | State::Quiet);
            (run.id.clone(), AgentView {
                id: run.id.clone(), parent: some(owner), group: false, provider: run.asked.provider, role: String::new(), title: run.title.clone(),
                model: some(&run.asked.model), effort: some(&run.asked.effort), state: state.word(), doing: String::new(), steps: None,
                started: run.started, updated: run.ended.or(run.started), ended: run.ended.filter(|_| done), record: true, cli: true, depth: None, task: None,
                swarm_phase: None, swarm_role: None, swarm_task: None, wake_mode: None,
            })
        });
        found.iter().map(|f| {
            let rec = self.records.get(&f.id);
            let state = if f.group { f.state.unwrap_or(match (working.contains(f.id.as_str()), live) { (true, _) => State::Running, (false, true) => State::Quiet, (false, false) => State::Interrupted }) }
                else { match states[&f.id] { State::Running if !working.contains(f.id.as_str()) => State::Quiet, s => s } };
            let done = !matches!(state, State::Running | State::Quiet);
            let title = [f.title.as_str(), rec.map(|r| r.prompt.as_str()).unwrap_or_default(), &f.role].into_iter().find(|t| !t.is_empty()).unwrap_or("Agent");
            let doing = f.doing.as_deref().filter(|s| !s.is_empty())
                .or_else(|| rec.map(|r| r.doing.as_str()).filter(|s| !s.is_empty()))
                .or_else(|| f.swarm_task.as_deref().filter(|s| !s.is_empty()))
                .unwrap_or_default()
                .to_owned();
            (f.id.clone(), AgentView {
                id: f.id.clone(), parent: f.parent.as_ref().filter(|p| known.contains(p.as_str())).cloned(),
                group: f.group, provider: prov, role: f.role.clone(), title: first_line(title, 160),
                model: rec.and_then(|r| r.model.clone()).or_else(|| f.model.clone()), effort: f.effort.clone().or_else(|| rec.and_then(|r| r.effort.clone())),
                state: state.word(), doing, steps: f.steps.or_else(|| rec.and_then(|r| r.steps)),
                started: f.started.or_else(|| rec.and_then(|r| r.started)), updated: rec.and_then(|r| r.updated),
                ended: if done { f.ended.or_else(|| rec.and_then(|r| r.updated)) } else { None }, record: f.path.is_some(), cli: false, depth: None, task: None,
                swarm_phase: f.swarm_phase.clone(), swarm_role: f.swarm_role.clone(), swarm_task: f.swarm_task.clone(), wake_mode: f.wake_mode.clone(),
            })
        }).chain(clis).collect()
    }
    fn news(&mut self, rollouts: &mut Rollouts, again: bool) -> Option<Value> {
        let (all, reset) = (self.look(rollouts), again || self.sent.is_empty());
        let news: Vec<&AgentView> = all.iter().filter(|(id, a)| reset || self.sent.get(*id) != Some(a)).map(|(_, a)| a).collect();
        let gone: Vec<&String> = self.sent.keys().filter(|id| !all.contains_key(*id)).collect();
        let line = (!news.is_empty() || !gone.is_empty() || (again && !self.sent.is_empty())).then(|| json!({ "id": self.source.task, "reset": reset, "agents": news, "gone": gone }));
        self.sent = all;
        line
    }
    fn run(&self, id: &str) -> Option<&Run> { self.runs.values().flat_map(|r| &r.list).chain(&self.unnamed).find(|r| r.id == id) }
    fn record_of(&self, agent: &str) -> Option<PathBuf> {
        let path = &self.records.get(agent)?.path;
        let full = path.with_file_name("transcript_full.jsonl");
        Some(if self.source.kind == ProviderKind::Antigravity && full.is_file() { full } else { path.clone() })
    }
}

fn sign_in_dir(account: &str, provider: &str, own: &str, variable: &str) -> Option<PathBuf> {
    if !account.is_empty() { if let Some(d) = home::account(account, provider).ok().map(|a| a.dir).filter(|d| !d.is_empty()) { return Some(PathBuf::from(d)); } }
    else if let Some(d) = std::env::var_os(variable).filter(|v| !v.is_empty()) { return Some(PathBuf::from(d)); }
    home::user().ok().map(|u| u.join(own))
}

fn record(db: &Board, id: u32) -> Option<(ProviderKind, PathBuf)> {
    if let Some((kind, path)) = session::transcript(db, id).filter(|(_, p)| p.exists()) { return Some((kind, path)); }
    let (provider, conv, account, _) = db.transcript_source(id).ok()??;
    let kind = ProviderKind::of(&provider)?;
    if conv.is_empty() || !conv.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') { return None; }
    let path = match kind {
        ProviderKind::Claude => None,
        ProviderKind::Antigravity => [agy::store(), agy::panel_store()].into_iter().flatten().filter_map(|r| agy::transcript(&r, &conv)).find(|p| p.is_file()),
        ProviderKind::Grok => folder(&sign_in_dir(&account, "grok", ".grok", "GROK_HOME")?.join("sessions")).into_iter().map(|c| c.join(&conv)).find(|d| d.is_dir()).map(|d| d.join("chat_history.jsonl")),
        ProviderKind::Codex => {
            let home = sign_in_dir(&account, "codex", ".codex", "CODEX_HOME")?;
            let own = |p: &PathBuf| rollout_id(p).as_deref() == Some(conv.as_str());
            let hex = conv.replace('-', "");
            let uuid_v7_secs = (hex.len() == 32 && hex.as_bytes().get(12) == Some(&b'7') && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| u64::from_str_radix(&hex[..12], 16).ok().map(|ms| ms / 1000))
                .flatten()
                .filter(|&s| s >= 86_400 && s <= now_u64().saturating_add(86_400 * 365));
            let mut day_dirs: Vec<PathBuf> = Vec::new();
            let mut push_around = |ts: u64| {
                for at in [ts.saturating_sub(86_400), ts, ts.saturating_add(86_400)] {
                    if at == 0 { continue; }
                    let dir = home.join("sessions").join(history::day(at).replace('-', "/"));
                    if !day_dirs.contains(&dir) && day_dirs.len() < 14 { day_dirs.push(dir); }
                }
            };
            if let Some(made) = uuid_v7_secs {
                push_around(made);
            } else {
                let stamps: Option<(i64, i64)> = db.conn().query_row(
                    "SELECT created, updated FROM tasks WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)),
                ).ok();
                if let Some((created, updated)) = stamps {
                    if let Ok(u) = u64::try_from(updated) { push_around(u); }
                    if let Ok(c) = u64::try_from(created) { push_around(c); }
                }
                push_around(now_u64());
            }
            day_dirs.iter().flat_map(|day| folder(day)).find(own)
                .or_else(|| folder(&home.join("archived_sessions")).into_iter().find(own))
        }
    }?;
    Some((kind, path))
}

/// Shared transcript locator across all providers (Claude, Codex, Grok, Antigravity), used when
/// `transcript.path` has not been written by CLI hooks (e.g. Antigravity, Codex Panel, Grok Panel).
pub(crate) fn locate_transcript(db: &Board, id: u32) -> Option<(ProviderKind, PathBuf)> {
    if let Some((kind, path)) = record(db, id) {
        if path.is_file() {
            return Some((kind, path));
        }
        if kind == ProviderKind::Grok {
            if let Some(dir) = path.parent() {
                for name in ["events.jsonl", "updates.jsonl", "usage.json"] {
                    let candidate = dir.join(name);
                    if candidate.is_file() {
                        return Some((kind, candidate));
                    }
                }
            }
        }
    }
    None
}

type KeptSource = (String, u32, i64, Option<(ProviderKind, PathBuf)>);

#[derive(Default)]
pub struct Sources { kept: HashMap<u32, KeptSource>, last: Vec<Source> }

impl Sources {
    pub fn changed(&mut self, db: &Board, board: &Snapshot) -> Option<Vec<Source>> {
        let present: HashSet<u32> = board.tasks.iter().map(|t| t.id).collect();
        self.kept.retain(|id, _| present.contains(id));
        let mut all = Vec::new();
        for t in board.tasks.iter().filter(|t| !t.provider.is_empty() && t.attempt > 0) {
            let live = matches!(t.state.as_str(), "starting" | "running" | "interrupted")
                || t.group == "running"
                || t.swarm.as_ref().is_some_and(crate::agy_swarm::is_active);
            if !self.kept.get(&t.id).is_some_and(|(s, a, u, f)| *s == t.session && *a == t.attempt && (f.is_some() || (!live && *u == t.updated))) {
                self.kept.insert(t.id, (t.session.clone(), t.attempt, t.updated, record(db, t.id)));
            }
            if let Some((kind, path)) = &self.kept[&t.id].3 { all.push((!live, std::cmp::Reverse(t.updated), Source { task: t.id, kind: *kind, path: path.clone(), live, procs: crate::procs::record(db.state_dir(), t.id, t.attempt) })); }
        }
        all.sort_by_key(|(rest, newest, _)| (*rest, *newest));
        let mut all: Vec<Source> = all.into_iter().map(|(.., s)| s).collect();
        let mut plain = all.clone();
        plain.sort_by_key(|s| s.task);
        if plain == self.last { return None; }
        self.last = plain;
        all.dedup_by_key(|s| s.task);
        Some(all)
    }
}

struct Page { entries: Vec<ShownEntry>, start: u64, whole: bool, next: u64 }
fn shown(at: u64, i: usize, e: &Entry, all: bool) -> ShownEntry {
    let size = e.text.chars().count();
    let cut = !all && size > CLIP;
    ShownEntry { o: at, i, at: e.at, kind: e.kind, text: if cut { clip_chars(&e.text, CLIP) } else { e.text.clone() }, name: e.name.clone(), call: e.call.clone(), size: cut.then_some(size), error: e.error }
}
pub(crate) fn own_start(kind: ProviderKind, file: &mut File, len: u64) -> u64 {
    if kind != ProviderKind::Codex { return 0; }
    let (mut left, mut first) = (0, true);
    lines(file, 0, len, |_, b| { if std::mem::take(&mut first) { left = read_line(kind, b).inherited.unwrap_or(0); } left = left.saturating_sub(1); left > 0 }).ok().filter(|_| !first).unwrap_or(0)
}
fn page(kind: ProviderKind, path: &Path, end: Option<u64>, begins: Option<u64>) -> Result<Page> {
    let mut file = File::open(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let len = file.metadata()?.len();
    let (begins, end, mut size) = (begins.unwrap_or_else(|| own_start(kind, &mut file, len)), end.unwrap_or(len).min(len), 512 << 10);
    loop {
        let from = end.saturating_sub(size).max(begins);
        let (mut part, mut entries, mut start) = (from > begins, Vec::new(), end);
        let next = lines(&mut file, from, end, |at, bytes| {
            if !std::mem::take(&mut part) { start = start.min(at); entries.extend(read_line(kind, bytes).entries.iter().enumerate().map(|(i, e)| shown(at, i, e, false))); }
            true
        })?;
        if entries.len() >= PAGE || from == begins || size > MOST_TAIL { return Ok(Page { entries, start, whole: from == begins, next }); }
        size *= 4;
    }
}

fn run_entries(run: &Run) -> Vec<Entry> {
    let mut out = Vec::new();
    push_ne(&mut out, run.started, "prompt", run.asked.prompt.clone());
    out.push(Entry { name: "command".to_owned(), call: run.id.clone(), ..entry(run.started, "tool", run.command.clone()) });
    let said = run.said();
    if !said.trim().is_empty() || run.ended.is_some() { out.push(Entry { call: run.id.clone(), error: run.state == State::Failed, ..entry(run.ended, "result", said) }); }
    out
}

/// Whether the last turn of a task's session has ended, by its own record, and what it said last.
pub(crate) fn answer_of(kind: ProviderKind, path: &Path) -> Option<(State, String)> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let begins = own_start(kind, &mut file, len);
    let mut size = 512 << 10;
    loop {
        let from = len.saturating_sub(size).max(begins);
        let mut part = from > begins;
        let (mut state, mut said, mut determined) = (State::Running, String::new(), false);
        lines(&mut file, from, len, |_, bytes| {
            if std::mem::take(&mut part) { return true; }
            let line = read_line(kind, bytes);
            for e in line.entries {
                match e.kind {
                    "prompt" => { said.clear(); state = State::Running; determined = true; }
                    "text" if !e.text.trim().is_empty() => { said = e.text; state = State::Running; determined = true; }
                    "tool" => state = State::Running,
                    _ => {}
                }
            }
            if let Some(end) = line.end { state = end; }
            true
        }).ok()?;
        if determined || from == begins || size > MOST_TAIL { return Some((state, said)); }
        size *= 4;
    }
}

pub(crate) fn answer(db: &Board, id: u32) -> Option<(State, String)> {
    let (kind, path) = record(db, id)?;
    answer_of(kind, &path)
}

struct Open { task: u32, agent: String, kind: ProviderKind, path: PathBuf, begins: u64, offset: u64 }
impl Open {
    fn line(&self, how: &str, more: Value) -> Value {
        let mut out = json!({ "id": self.task, "agent": self.agent, "how": how });
        for (k, v) in more.as_object().into_iter().flatten() { out[k] = v.clone(); }
        out
    }
    fn start(&mut self) -> Value {
        if let Ok(mut file) = File::open(&self.path) { let len = file.metadata().map(|m| m.len()).unwrap_or_default(); self.begins = own_start(self.kind, &mut file, len); }
        match page(self.kind, &self.path, None, Some(self.begins)) {
            Ok(p) => { self.offset = p.next; self.line("start", json!({ "entries": p.entries, "from": p.start, "whole": p.whole, "path": self.path })) }
            Err(e) => self.line("start", json!({ "entries": [], "from": 0, "whole": true, "error": format!("{e:#}") })),
        }
    }
    fn more(&mut self) -> Option<Value> {
        let mut file = File::open(&self.path).ok()?;
        let len = file.metadata().ok()?.len();
        if len < self.offset { return Some(self.start()); }
        if len == self.offset { return None; }
        let mut entries = Vec::new();
        self.offset = lines(&mut file, self.offset, len, |at, b| { entries.extend(read_line(self.kind, b).entries.iter().enumerate().map(|(i, e)| shown(at, i, e, false))); true }).ok()?;
        (!entries.is_empty()).then(|| self.line("more", json!({ "entries": entries })))
    }
}

pub enum Ask { Sources(Vec<Source>), Open(Vec<(u32, String)>), Before(u32, String, u64), Entry(u32, String, u64, usize), Again }
pub fn watch() -> (Sender<Ask>, Receiver<(&'static str, Value)>) {
    let ((ask, asked), (tell, told)) = (mpsc::channel(), mpsc::channel());
    thread::spawn(move || read(&asked, &tell));
    (ask, told)
}

fn read(asked: &Receiver<Ask>, tell: &Sender<(&'static str, Value)>) {
    let mut trees: Vec<Tree> = Vec::new();
    let mut rollouts: Rollouts = Default::default();
    let mut open: Vec<Open> = Vec::new();
    let mut wanted: Vec<(u32, String)> = Vec::new();
    let (mut again, mut next) = (false, Instant::now());
    let mut ran: HashMap<(u32, String), Value> = HashMap::new();
    loop {
        let first = match asked.recv_timeout(Duration::from_millis(if trees.iter().all(|t| t.read) { 250 } else { 1 })) {
            Ok(ask) => Some(ask), Err(RecvTimeoutError::Timeout) => None, Err(RecvTimeoutError::Disconnected) => return,
        };
        for ask in first.into_iter().chain(asked.try_iter()) {
            match ask {
                Ask::Sources(sources) => {
                    let mut kept: HashMap<u32, Tree> = trees.drain(..).map(|t| (t.source.task, t)).collect();
                    trees = sources.into_iter().map(|source| match kept.remove(&source.task) {
                        Some(mut t) if t.source.path == source.path => { t.read &= t.source.live == source.live; t.source = source; t }
                        old => { let mut t = Tree::new(source); t.back = crate::cli_runs::FEED_READ; t.sent = old.map(|o| o.sent).unwrap_or_default(); t }
                    }).collect();
                    for (id, t) in kept { if !t.sent.is_empty() && tell.send(("agents", json!({ "id": id, "reset": true, "agents": [], "gone": [] }))).is_err() { return; } }
                }
                Ask::Open(list) => { open.clear(); ran.clear(); wanted = list; wanted.truncate(MOST_OPEN); }
                Ask::Before(task, agent, before) => if let Some(o) = open.iter().find(|o| o.task == task && o.agent == agent) {
                    let line = match page(o.kind, &o.path, Some(before), Some(o.begins)) {
                        Ok(p) => o.line("before", json!({ "entries": p.entries, "from": p.start, "whole": p.whole, "before": before })),
                        Err(e) => o.line("before", json!({ "entries": [], "from": before, "whole": false, "before": before, "error": format!("{e:#}") })),
                    };
                    if tell.send(("agent_log", line)).is_err() { return; }
                },
                Ask::Entry(task, agent, at, i) => if let Some(o) = open.iter().find(|o| o.task == task && o.agent == agent) {
                    let mut found: Option<ShownEntry> = None;
                    if let Ok(mut f) = File::open(&o.path) { let _ = lines(&mut f, at, u64::MAX, |_, b| { found = read_line(o.kind, b).entries.get(i).map(|e| shown(at, i, e, true)); false }); }
                    if tell.send(("agent_log", o.line("entry", json!({ "entries": [found] })))).is_err() { return; }
                },
                Ask::Again => again = true,
            }
        }
        ran.retain(|(task, agent), _| wanted.iter().any(|(t, a)| t == task && a == agent));
        wanted.retain(|(task, agent)| {
            let Some(tree) = trees.iter().find(|t| t.source.task == *task) else { return true };
            // A command is part of another record, so all of it is sent again when it changes.
            if let Some(run) = tree.run(agent) {
                let entries: Vec<ShownEntry> = run_entries(run).iter().enumerate().map(|(i, e)| shown(i as u64, 0, e, true)).collect();
                let line = json!({ "id": task, "agent": agent, "how": "start", "entries": entries, "from": 0, "whole": true, "path": tree.source.path });
                if ran.get(&(*task, agent.clone())) != Some(&line) { let _ = tell.send(("agent_log", line.clone())); ran.insert((*task, agent.clone()), line); }
                return true;
            }
            let Some(path) = tree.record_of(agent) else { return true };
            let mut o = Open { task: *task, agent: agent.clone(), kind: tree.source.kind, path, begins: 0, offset: 0 };
            let _ = tell.send(("agent_log", o.start()));
            open.push(o);
            false
        });
        for o in &mut open { if let Some(line) = o.more() { if tell.send(("agent_log", line)).is_err() { return; } } }
        let (due, looked, mut one) = (Instant::now() >= next, Instant::now(), false);
        for tree in &mut trees {
            let fresh = !tree.read && !one; one |= fresh;
            if fresh || again || (due && tree.source.live && tree.read) {
                if let Some(line) = tree.news(&mut rollouts, again) { if tell.send(("agents", line)).is_err() { return; } }
            }
        }
        again = false;
        if due { next = Instant::now() + (looked.elapsed() * 4).max(Duration::from_secs(1)); }
    }
}

/// One task's agents, kept so that the next look reads only what its records have gained.
#[derive(Default)]
pub(crate) struct Kept(Option<Tree>);

impl Kept {
    pub(crate) fn list(&mut self, db: &Board, id: u32, live: bool) -> Vec<Value> {
        with_rollouts_cache(|rollouts| list_views(self, db, id, live, rollouts))
            .into_iter().filter_map(|a| serde_json::to_value(a).ok()).collect()
    }
}

fn list_views(kept: &mut Kept, db: &Board, id: u32, live: bool, rollouts: &mut Rollouts) -> Vec<AgentView> {
    let Some((kind, path)) = record(db, id) else { kept.0 = None; return Vec::new() };
    let source = Source { task: id, kind, path, live, procs: db.processes(id) };
    let mut tree = match kept.0.take() {
        Some(t) if t.source.path == source.path && t.source.kind == kind => Tree { source, ..t },
        _ => Tree::new(source),
    };
    let mut all: Vec<AgentView> = tree.look(rollouts).into_values().collect();
    kept.0 = Some(tree);
    all.sort_by(|a, b| a.started.unwrap_or(u64::MAX).cmp(&b.started.unwrap_or(u64::MAX)).then_with(|| a.id.cmp(&b.id)));
    let mut children: HashMap<Option<&str>, Vec<usize>> = HashMap::new();
    for (idx, a) in all.iter().enumerate() { children.entry(a.parent.as_deref()).or_default().push(idx); }
    let (mut out, mut stack) = (Vec::with_capacity(all.len()), Vec::new());
    for &idx in children.get(&None).into_iter().flatten().rev() { stack.push((idx, 0usize)); }
    while let Some((idx, depth)) = stack.pop() {
        if out.len() >= all.len() { break; }
        let mut a = all[idx].clone(); a.depth = Some(depth);
        for &k in children.get(&Some(all[idx].id.as_str())).into_iter().flatten().rev() { stack.push((k, depth + 1)); }
        out.push(a);
    }
    out
}
pub fn list(db: &Board, id: u32, live: bool) -> Vec<Value> { Kept::default().list(db, id, live) }

#[derive(Serialize)]
#[serde(untagged)]
enum ToldRow { Task { task: u32, depth: usize, title: String, state: String, provider: String, model: String, doing: String }, Agent(Box<AgentView>) }

pub fn told(db: &mut Board, id: u32, agent: Option<&str>, as_json: bool) -> Result<String> {
    let is_task_live = |t: &crate::board::Task| {
        matches!(t.state.as_str(), "starting" | "running" | "interrupted")
            || t.group == "running"
            || t.swarm.as_ref().is_some_and(crate::agy_swarm::is_active)
    };
    if let Some(agent) = agent {
        let task = db.task(id)?;
        let entries = log(db, id, is_task_live(&task), agent)?;
        if as_json { return Ok(serde_json::to_string(&entries)? + "\n"); }
        let mut out = String::new();
        for e in entries {
            let at = e.at.map(|at| history::local(at, "%H:%M:%S ")).unwrap_or_default();
            let head = [e.kind, &e.name].into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
            out.push_str(&format!("{at}{head}{}\n", if e.error { " (failed)" } else { "" }));
            for line in e.text.lines() { out.push_str(&format!("  {line}\n")); }
        }
        return Ok(plain(&out));
    }
    let board = db.snapshot()?;
    let by_id: HashMap<u32, usize> = board.tasks.iter().enumerate().map(|(i, t)| (t.id, i)).collect();
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    for t in &board.tasks { if let Some(p) = t.parent { kids.entry(p).or_default().push(t.id); } }
    let (mut rows, mut open, mut seen, mut rollouts) = (Vec::new(), vec![(id, 0usize)], HashSet::new(), Rollouts::default());
    while let Some((tid, depth)) = open.pop() {
        let Some(&idx) = by_id.get(&tid).filter(|_| seen.insert(tid)) else { continue };
        let t = &board.tasks[idx];
        rows.push(ToldRow::Task { task: t.id, depth, title: t.title.clone(), state: t.state.clone(), provider: t.provider.clone(), model: t.model.clone(), doing: t.line.clone() });
        for mut a in list_views(&mut Kept::default(), db, tid, is_task_live(t), &mut rollouts) { a.task = Some(tid); a.depth = Some(depth + 1 + a.depth.unwrap_or(0)); rows.push(ToldRow::Agent(Box::new(a))); }
        for &kid in kids.get(&tid).into_iter().flatten().rev() { open.push((kid, depth + 1)); }
    }
    anyhow::ensure!(!rows.is_empty(), "Unknown task #{id}");
    if as_json { return Ok(serde_json::to_string(&rows)? + "\n"); }
    let mut out = String::new();
    for row in &rows {
        let (depth, name, title, state, role, model, steps, doing) = match row {
            ToldRow::Task { task, depth, title, state, model, doing, .. } => (*depth, format!("#{task}"), title.as_str(), state.as_str(), "", model.as_str(), None, doing.as_str()),
            ToldRow::Agent(a) => (a.depth.unwrap_or(0), a.id.clone(), a.title.as_str(), a.state, a.role.as_str(), a.model.as_deref().unwrap_or(""), a.steps, a.doing.as_str()),
        };
        let (pad, steps_s) = ("  ".repeat(depth), steps.map(|n| format!("{n} steps")).unwrap_or_default());
        let facts = [state, role, model, &steps_s].into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(", ");
        out.push_str(&format!("{pad}{name}  {title}  ({facts})\n"));
        if matches!(state, "running" | "quiet") && !doing.is_empty() { out.push_str(&format!("{pad}  {}\n", first_line(doing, 120))); }
    }
    Ok(plain(&out))
}
fn plain(text: &str) -> String { text.chars().filter(|c| matches!(c, '\n' | '\t') || !c.is_control()).collect() }

pub fn log(db: &Board, id: u32, live: bool, agent: &str) -> Result<Vec<Entry>> {
    let (kind, path) = record(db, id).with_context(|| format!("#{id} has no session record to read"))?;
    let mut tree = Tree::new(Source { task: id, kind, path, live, procs: db.processes(id) });
    let all = with_rollouts_cache(|rollouts| tree.look(rollouts));
    let mut hits = all.keys().filter(|k| k.starts_with(agent));
    let found = match (hits.next(), hits.next()) {
        (Some(one), None) => one.clone(),
        (Some(_), Some(_)) if all.contains_key(agent) => agent.to_owned(),
        (Some(_), Some(_)) => anyhow::bail!("More than one agent of #{id} starts with {agent}"),
        _ => anyhow::bail!("#{id} has no agent {agent}. See  entomatica agents {id}"),
    };
    if let Some(run) = tree.run(&found) { return Ok(run_entries(run)); }
    let path = tree.record_of(&found).with_context(|| format!("{found} keeps no record of its own"))?;
    let mut file = File::open(&path).with_context(|| format!("Cannot read {}", path.display()))?;
    let len = file.metadata()?.len();
    let (begins, mut out) = (own_start(kind, &mut file, len), Vec::new());
    lines(&mut file, begins, len, |_, bytes| { out.extend(read_line(kind, bytes).entries); true })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn answer_of_reads_large_transcript_from_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("large.jsonl");
        let mut f = File::create(&path).unwrap();
        // Write > 4 MiB of earlier turns before the final prompt + reply.
        let filler = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"old reply filler padding 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}]}}"#;
        let mut written = 0usize;
        while written < 4 * 1024 * 1024 {
            writeln!(f, "{filler}").unwrap();
            written += filler.len() + 1;
        }
        writeln!(f, r#"{{"type":"user","message":{{"role":"user","content":"final prompt"}}}}"#).unwrap();
        writeln!(f, r#"{{"type":"assistant","message":{{"role":"assistant","stop_reason":"end_turn","content":[{{"type":"text","text":"final answer"}}]}}}}"#).unwrap();
        f.flush().unwrap();

        assert_eq!(answer_of(ProviderKind::Claude, &path), Some((State::Completed, "final answer".to_owned())));
    }

    #[test]
    fn kept_agents_read_only_what_a_record_has_gained() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        Board::init(&root, 1).unwrap();
        let mut db = Board::open(&root).unwrap();
        let id = db.add(Some("Task"), true, false, &crate::board::Fields::default()).unwrap();
        db.conn().execute("UPDATE tasks SET provider='claude' WHERE id=?1", [id]).unwrap();
        let (session, agent) = (root.join("s.jsonl"), root.join("s/subagents/agent-a1.jsonl"));
        fs::create_dir_all(agent.parent().unwrap()).unwrap();
        fs::write(&session, "{}\n").unwrap();
        db.set_fact(id, "transcript.path", &session.to_string_lossy()).unwrap();
        let prompt = |text: &str| format!("{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\"}}}}\n");
        let reply = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"on it"}]}}"#;
        fs::write(&agent, prompt("first")).unwrap();
        let mut kept = Kept::default();
        assert_eq!(kept.list(&db, id, true)[0]["title"], "first");

        // Lines already read are changed in place, which only a reader that starts again can see.
        fs::write(&agent, format!("{}{reply}\n", prompt("other"))).unwrap();
        let next = kept.list(&db, id, true);
        assert_eq!((&next[0]["title"], &next[0]["doing"]), (&json!("first"), &json!("on it")));
        assert_eq!(list(&db, id, true)[0]["title"], "other");

        // Another session's record starts from its own beginning.
        db.set_fact(id, "transcript.path", &root.join("t.jsonl").to_string_lossy()).unwrap();
        fs::write(root.join("t.jsonl"), "{}\n").unwrap();
        assert!(kept.list(&db, id, true).is_empty());
    }
}
