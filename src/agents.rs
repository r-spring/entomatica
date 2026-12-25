//! Every agent a task's session started, at every depth, for every provider: the tree of them,
//! and all that each one was told, said, thought, ran and got back.
//!
//! Nothing here asks a session anything. Each provider's own program writes a record for each
//! agent as it works, and this only reads those files: no hook is added, no request is sent, no
//! file is locked or written, and no provider database is opened. A session cannot tell that it
//! is read. Where the records are, and what says who started whom:
//!
//! - Claude: `<session>/subagents/**/agent-<id>.jsonl`, with `agent-<id>.meta.json` beside it,
//!   which names the agent that started it (`parentAgentId`). The agents of a workflow are in
//!   `workflows/<run>/`, whose `journal.jsonl` says which have started and ended.
//! - Codex: each agent is a thread with a rollout of its own under `sessions/<day>/`, or
//!   `archived_sessions/`. Its first line names its parent's thread.
//! - Grok: `<session>/subagents/<id>/meta.json`, and a session folder of the agent's own, which
//!   has a `subagents` folder in turn.
//! - Antigravity: the record of a conversation says which conversation each agent it made is.
//!
//! These records are large: hundreds of megabytes for one session are not rare. So the reading is
//! done on a thread of its own (`watch`), a file is read once and then only for what was added to
//! it, and one that was already large when first seen is read at its start and its end. Such an
//! agent has no count of steps, since what lies between was not counted.
use crate::board::{Board, Snapshot};
use crate::transcripts::{parse_iso8601_secs, ProviderKind};
use crate::{agy, history, home, session};
use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A record up to this long is read whole when first seen, while its session runs.
const WHOLE_LIVE: u64 = 8 << 20;
/// The same for a session that has ended, of which a board may have hundreds.
const WHOLE: u64 = 1 << 20;
const HEAD: u64 = 256 << 10;
const TAIL: u64 = 256 << 10;
/// The most of a record's end that is looked through for its last complete line.
const MOST_TAIL: u64 = 32 << 20;
/// The longest line read. A picture in a tool's answer makes lines of many megabytes.
const MOST_LINE: usize = 64 << 20;
/// An agent of a running session that has written nothing for this long is `quiet`, unless one of
/// its own agents is at work. The board's own limit for a silent sub-agent (`background::SILENT`).
const QUIET: u64 = 15 * 60;
const MOST_AGENTS: usize = 4000;
const MOST_DEPTH: usize = 6;
/// The most characters of one entry sent before the client asks for all of it.
const CLIP: usize = 4000;
/// How many entries of a record are sent at first, and each time earlier ones are asked for.
const PAGE: usize = 80;
/// The most records a client reads at once.
const MOST_OPEN: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum State {
    #[default]
    Running,
    Quiet,
    Completed,
    Failed,
    Interrupted,
}

impl State {
    fn word(self) -> &'static str {
        match self {
            State::Running => "running",
            State::Quiet => "quiet",
            State::Completed => "completed",
            State::Failed => "failed",
            State::Interrupted => "interrupted",
        }
    }
}

/// One thing in an agent's record: what it was told (`prompt`), said (`text`), thought
/// (`thinking`), ran (`tool`), got back (`result`), or what happened to it (`note`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub at: Option<u64>,
    pub kind: &'static str,
    pub name: String,
    pub text: String,
    /// The call a tool and its result share.
    pub call: String,
    pub error: bool,
}

/// What one line of a record says.
#[derive(Default)]
struct Line {
    entries: Vec<Entry>,
    /// The agent's turn ended here, and how.
    end: Option<State>,
    model: Option<String>,
    effort: Option<String>,
    /// Antigravity: agents asked for (role and first words of the task), and one that was made.
    asked: Vec<(String, String)>,
    made: Option<String>,
    /// Codex: how many of the record's first lines are its parent's history.
    inherited: Option<u64>,
}

// ---------------------------------------------------------------------------------------------
// What a line of each provider's record says

fn word<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default().trim()
}

fn first_line(text: &str, most: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    line.chars().take(most).collect()
}

fn time(value: &Value) -> Option<u64> {
    ["timestamp", "created_at", "ts"].iter().find_map(|key| moment(value.get(*key)?))
}

fn moment(value: &Value) -> Option<u64> {
    match value {
        Value::String(text) => parse_iso8601_secs(text),
        Value::Number(n) => n.as_u64().map(|n| if n >= 10_000_000_000 { n / 1000 } else { n }),
        _ => None,
    }
}

// The words of a message's content: a string, or a list of parts. A picture is named.
fn words(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(text) => Some(text.clone()),
                Value::Object(_) => match word(part, "type") {
                    "image" | "input_image" => Some("[picture]".to_owned()),
                    "tool_reference" => Some(word(part, "tool_name").to_owned()),
                    _ => part.get("text").or_else(|| part.get("content")).and_then(Value::as_str).map(str::to_owned),
                },
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

/// What a tool acts on, which comes first in what it was given.
const LEAD: [&str; 8] = ["command", "CommandLine", "file_path", "TargetFile", "pattern", "query", "url", "description"];

// What a tool was given, as a person reads it: each value under its name, and a lone one as it is.
fn given(input: &Value) -> String {
    let shown = |value: &Value| match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    };
    match input {
        Value::Object(map) if map.len() == 1 => map.values().next().map(shown).unwrap_or_default(),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by_key(|k| LEAD.iter().position(|l| l == k).unwrap_or(LEAD.len()));
            keys.iter().map(|k| format!("{k}: {}", shown(&map[*k]))).collect::<Vec<_>>().join("\n")
        }
        Value::Null => String::new(),
        other => shown(other),
    }
}

// Arguments that may be JSON written out in a string.
fn arguments(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(text)) => match serde_json::from_str::<Value>(text) {
            Ok(parsed @ Value::Object(_)) => parsed,
            _ => Value::String(text.clone()),
        },
        Some(other) => other.clone(),
        None => Value::Null,
    }
}

fn entry(at: Option<u64>, kind: &'static str, text: impl Into<String>) -> Entry {
    Entry { at, kind, text: text.into(), ..Entry::default() }
}

fn read_line(kind: ProviderKind, bytes: &[u8]) -> Line {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return Line::default();
    };
    match kind {
        ProviderKind::Claude => claude_line(&value),
        ProviderKind::Codex => codex_line(&value),
        ProviderKind::Grok => grok_line(&value),
        ProviderKind::Antigravity => agy_line(&value),
    }
}

fn claude_line(v: &Value) -> Line {
    let mut line = Line::default();
    let (kind, at, message) = (word(v, "type"), time(v), &v["message"]);
    if kind == "system" && word(v, "subtype") == "compact_boundary" {
        line.entries.push(entry(at, "note", "Its context was compacted"));
    }
    if !matches!(kind, "user" | "assistant") {
        return line;
    }
    let single;
    let parts: &[Value] = match &message["content"] {
        Value::Array(parts) => parts,
        Value::String(text) => {
            single = [json!({ "type": "text", "text": text })];
            &single
        }
        _ => &[],
    };
    if kind == "user" {
        for part in parts {
            if word(part, "type") == "tool_result" {
                line.entries.push(Entry {
                    call: word(part, "tool_use_id").to_owned(),
                    error: part["is_error"] == true,
                    ..entry(at, "result", words(&part["content"]))
                });
                continue;
            }
            let text = words(&json!([part]));
            if text.trim_start().starts_with("[Request interrupted") {
                line.entries.push(entry(at, "note", text));
                line.end = Some(State::Interrupted);
            } else if v["isMeta"] == true {
                line.entries.push(entry(at, "note", text));
            } else if !text.trim().is_empty() {
                line.entries.push(entry(at, "prompt", text));
            }
        }
        return line;
    }
    let model = word(message, "model");
    if !model.is_empty() && model != "<synthetic>" {
        line.model = Some(model.to_owned());
    }
    for part in parts {
        match word(part, "type") {
            "text" => line.entries.push(entry(at, "text", word(part, "text"))),
            "thinking" => line.entries.push(entry(at, "thinking", word(part, "thinking"))),
            "tool_use" | "server_tool_use" => {
                let name = word(part, "name");
                line.entries.push(Entry { name: name.to_owned(), call: word(part, "id").to_owned(), ..entry(at, "tool", given(&part["input"])) });
                // An agent that hands its answer over by a tool ends its turn with that call.
                if matches!(name, "SubagentHandback" | "StructuredOutput") {
                    line.end = Some(State::Completed);
                }
            }
            _ => {}
        }
    }
    if v["isApiErrorMessage"] == true {
        line.end = Some(State::Failed);
        line.entries.iter_mut().for_each(|e| e.error = true);
    } else if matches!(word(message, "stop_reason"), "end_turn" | "stop_sequence") {
        line.end = Some(State::Completed);
    } else if word(message, "stop_reason") == "refusal" {
        line.end = Some(State::Failed);
    }
    line
}

fn codex_line(v: &Value) -> Line {
    let mut line = Line::default();
    let (at, p) = (time(v), &v["payload"]);
    match (word(v, "type"), word(p, "type")) {
        ("session_meta", _) => line.inherited = p["subagent_history_start_ordinal"].as_u64(),
        ("turn_context", _) => {
            line.model = p["model"].as_str().map(str::to_owned);
            line.effort = p["effort"].as_str().or_else(|| p["reasoning_effort"].as_str()).map(str::to_owned);
        }
        ("compacted", _) => line.entries.push(entry(at, "note", "Its context was compacted")),
        ("event_msg", "task_complete") => {
            let error = word(&p["error"], "message");
            if error.is_empty() {
                line.end = Some(State::Completed);
            } else {
                line.entries.push(Entry { error: true, ..entry(at, "note", error) });
                line.end = Some(State::Failed);
            }
        }
        ("event_msg", "turn_aborted") => {
            line.entries.push(entry(at, "note", "Its turn was interrupted"));
            line.end = Some(State::Interrupted);
        }
        ("event_msg", "error") => line.entries.push(Entry { error: true, ..entry(at, "note", word(p, "message")) }),
        // A command run from inside a script of the agent's own: its output is in the script's.
        ("event_msg", "item_completed") if word(&p["item"], "type") == "CommandExecution" => {
            let command = match &p["item"]["command"] {
                Value::Array(list) => list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "),
                other => words(other),
            };
            if !command.is_empty() {
                line.entries.push(entry(at, "ran", command));
            }
        }
        ("response_item", "message") => {
            let text = words(&p["content"]);
            match word(p, "role") {
                "assistant" => line.entries.push(entry(at, "text", text)),
                // Instructions and surroundings that Codex adds are not what the agent was told.
                "user" if !text.starts_with("# AGENTS.md instructions") && !text.trim_start().starts_with("<environment_context>") => {
                    line.entries.push(entry(at, "prompt", text));
                }
                _ => {}
            }
        }
        ("response_item", "agent_message") => {
            let mut text = words(&p["content"]);
            if p["content"].as_array().into_iter().flatten().any(|c| word(c, "type") == "encrypted_content") {
                text.push_str("(Codex keeps the words of this message encrypted, so only it can read them.)");
            }
            line.entries.push(Entry { name: word(p, "author").to_owned(), ..entry(at, "prompt", text) });
        }
        ("response_item", "reasoning") => {
            let text = words(&p["summary"]);
            if !text.trim().is_empty() {
                line.entries.push(entry(at, "thinking", text));
            }
        }
        ("response_item", "function_call" | "custom_tool_call" | "local_shell_call" | "web_search_call" | "tool_search_call") => {
            let input = ["arguments", "input", "action"].iter().find_map(|k| p.get(*k));
            let name = if word(p, "name").is_empty() { word(p, "type").trim_end_matches("_call") } else { word(p, "name") };
            line.entries.push(Entry { name: name.to_owned(), call: word(p, "call_id").to_owned(), ..entry(at, "tool", given(&arguments(input))) });
        }
        ("response_item", "function_call_output" | "custom_tool_call_output") => {
            let text = match &p["output"] {
                Value::Object(map) if map.contains_key("content") => words(&map["content"]),
                other => words(other),
            };
            line.entries.push(Entry { call: word(p, "call_id").to_owned(), ..entry(at, "result", text) });
        }
        _ => {}
    }
    line
}

// A text without the blocks a program put into it for the model alone.
fn without(text: &str, tag: &str) -> String {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        out.push_str(&rest[..start]);
        match rest[start..].find(&close) {
            Some(end) => rest = &rest[start + end + close.len()..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn grok_line(v: &Value) -> Line {
    let mut line = Line::default();
    let at = time(v);
    match word(v, "type") {
        "user" => {
            let text = without(&words(&v["content"]), "system-reminder").replace("<user_query>", "").replace("</user_query>", "");
            if !text.trim().is_empty() {
                line.entries.push(entry(at, "prompt", text.trim()));
            }
        }
        "reasoning" => {
            let text = words(&v["summary"]);
            if !text.trim().is_empty() {
                line.entries.push(entry(at, "thinking", text));
            }
        }
        "assistant" => {
            let text = words(&v["content"]);
            if !text.trim().is_empty() {
                line.entries.push(entry(at, "text", text));
            }
            let calls = v["tool_calls"].as_array().map(Vec::as_slice).unwrap_or_default();
            for call in calls {
                line.entries.push(Entry { name: word(call, "name").to_owned(), call: word(call, "id").to_owned(), ..entry(at, "tool", given(&arguments(call.get("arguments")))) });
            }
            // An answer with no tool in it ends the turn.
            if calls.is_empty() {
                line.end = Some(State::Completed);
            }
            line.model = v["model_id"].as_str().map(str::to_owned);
            line.effort = v["reasoning_effort"].as_str().map(str::to_owned);
        }
        "tool_result" => line.entries.push(Entry { call: word(v, "tool_call_id").to_owned(), ..entry(at, "result", words(&v["content"])) }),
        _ => {}
    }
    line
}

fn unquoted(text: &str) -> String {
    serde_json::from_str::<String>(text.trim()).unwrap_or_else(|_| text.trim().to_owned())
}

fn agy_line(v: &Value) -> Line {
    let mut line = Line::default();
    let (at, content) = (time(v), words(&v["content"]));
    line.model = v["model"].as_str().map(str::to_owned);
    let calls = v["tool_calls"].as_array().map(Vec::as_slice).unwrap_or_default();
    match word(v, "type") {
        "USER_INPUT" => line.entries.push(entry(at, "prompt", content)),
        // An agent's task, and every message to it, comes as a message of the system.
        "SYSTEM_MESSAGE" => match content.split_once(" content=") {
            Some((head, said)) if head.contains("[Message]") => {
                line.entries.push(entry(at, "prompt", said.replace("</SYSTEM_MESSAGE>", "").trim()));
            }
            _ => line.entries.push(entry(at, "note", content)),
        },
        "PLANNER_RESPONSE" => {
            if !word(v, "thinking").is_empty() {
                line.entries.push(entry(at, "thinking", word(v, "thinking")));
            }
            if !content.trim().is_empty() {
                line.entries.push(entry(at, "text", content));
            }
            for call in calls {
                let name = if word(call, "name").is_empty() { word(&call["function"], "name") } else { word(call, "name") };
                let mut input = arguments(["args", "input", "arguments"].iter().find_map(|k| call.get(*k)));
                // Each argument is written as JSON of its own.
                if let Some(map) = input.as_object_mut() {
                    for value in map.values_mut() {
                        if let Value::String(text) = value {
                            *text = unquoted(text);
                        }
                    }
                }
                if name == "invoke_subagent" {
                    let title = Some(word(&input, "Role")).filter(|r| !r.is_empty()).unwrap_or_else(|| word(&input, "Prompt"));
                    line.asked.push((word(&input, "TypeName").to_owned(), first_line(title, 120)));
                }
                line.entries.push(Entry { name: name.to_owned(), ..entry(at, "tool", given(&input)) });
            }
            if word(v, "status").starts_with("CANCEL") {
                line.end = Some(State::Interrupted);
            } else if calls.is_empty() {
                line.end = Some(State::Completed);
            }
        }
        "ERROR_MESSAGE" => {
            let said = words(&v["error"]);
            line.entries.push(Entry { error: true, ..entry(at, "note", if said.is_empty() { content } else { said }) });
            line.end = Some(State::Failed);
        }
        "CHECKPOINT" => line.entries.push(entry(at, "note", "Its context was compacted")),
        _ if word(v, "source") == "MODEL" => {
            let mut body = content.as_str();
            while let Some((head, rest)) = body.split_once('\n') {
                if !head.starts_with("Created At:") && !head.starts_with("Completed At:") {
                    break;
                }
                body = rest;
            }
            // Only the program's own words at the start say that an agent was made: a file that
            // was read may hold the same words.
            if let Some(rest) = body.strip_prefix("Created the following subagent") {
                line.made = rest
                    .split_once("\"conversationId\"")
                    .and_then(|(_, after)| after.split('"').nth(1))
                    .map(str::to_owned);
            }
            line.entries.push(Entry { error: word(v, "status") == "ERROR", ..entry(at, "result", body) });
        }
        _ => {}
    }
    line
}

// ---------------------------------------------------------------------------------------------
// Reading a record

/// Give each complete line of `file` from `from` on, and where it starts, to `each`. Answers
/// where the next line will start. `each` answers false to stop after a line.
fn lines(file: &mut File, from: u64, to: u64, mut each: impl FnMut(u64, &[u8]) -> bool) -> std::io::Result<u64> {
    file.seek(SeekFrom::Start(from))?;
    let mut chunk = vec![0u8; 1 << 20];
    let (mut kept, mut begins, mut at) = (Vec::new(), from, from);
    while at < to {
        let want = usize::try_from(to - at).unwrap_or(usize::MAX).min(chunk.len());
        let n = file.read(&mut chunk[..want])?;
        if n == 0 {
            break;
        }
        let mut bytes = &chunk[..n];
        while let Some(end) = bytes.iter().position(|b| *b == b'\n') {
            let go = if kept.is_empty() {
                each(begins, &bytes[..end])
            } else {
                if kept.len() + end <= MOST_LINE {
                    kept.extend_from_slice(&bytes[..end]);
                }
                let go = each(begins, &kept);
                kept.clear();
                go
            };
            at += end as u64 + 1;
            bytes = &bytes[end + 1..];
            begins = at;
            if !go {
                return Ok(begins);
            }
        }
        if kept.len() + bytes.len() <= MOST_LINE {
            kept.extend_from_slice(bytes);
        }
        at += bytes.len() as u64;
    }
    Ok(begins)
}

fn changed(meta: &fs::Metadata) -> Option<u64> {
    meta.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default()
}

/// What a record says of its agent so far, and how far it has been read.
struct Record {
    kind: ProviderKind,
    path: PathBuf,
    offset: u64,
    // Lines still to pass over: a forked Codex thread starts with its parent's history.
    skip: u64,
    seen: u64,
    steps: Option<u32>,
    state: State,
    prompt: String,
    doing: String,
    model: Option<String>,
    effort: Option<String>,
    started: Option<u64>,
    updated: Option<u64>,
    asked: VecDeque<(String, String)>,
    // The agents an Antigravity conversation made: conversation, role and title.
    made: Vec<(String, String, String)>,
}

impl Record {
    fn new(kind: ProviderKind, path: &Path) -> Self {
        Self {
            kind,
            path: path.to_owned(),
            offset: 0,
            skip: 0,
            seen: 0,
            steps: Some(0),
            state: State::Running,
            prompt: String::new(),
            doing: String::new(),
            model: None,
            effort: None,
            started: None,
            updated: None,
            asked: VecDeque::new(),
            made: Vec::new(),
        }
    }

    fn take(&mut self, bytes: &[u8]) {
        self.seen += 1;
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        let line = read_line(self.kind, bytes);
        if let Some(n) = line.inherited.filter(|_| self.seen == 1) {
            self.skip = n.saturating_sub(1);
        }
        self.model = line.model.or(self.model.take());
        self.effort = line.effort.or(self.effort.take());
        for e in line.entries {
            self.started = self.started.or(e.at);
            self.updated = self.updated.max(e.at);
            match e.kind {
                "prompt" => {
                    if self.prompt.is_empty() {
                        self.prompt = first_line(&e.text, 160);
                    }
                    self.state = State::Running;
                }
                "text" | "thinking" => {
                    let said = first_line(&e.text, 160);
                    if !said.is_empty() {
                        self.doing = said;
                    }
                    self.state = State::Running;
                }
                "tool" => {
                    self.steps = self.steps.map(|n| n.saturating_add(1));
                    let on = first_line(&e.text, 160);
                    // "Bash cargo test", not "Bash command: cargo test".
                    let on = on.split_once(": ").filter(|(key, _)| LEAD.contains(key)).map_or(on.as_str(), |(_, rest)| rest);
                    self.doing = format!("{} {on}", e.name).trim().to_owned();
                    self.state = State::Running;
                }
                "note" if e.error => self.doing = first_line(&e.text, 160),
                _ => {}
            }
        }
        if let Some(end) = line.end {
            self.state = end;
        }
        self.asked.extend(line.asked);
        if let Some(id) = line.made {
            let (role, title) = self.asked.pop_front().unwrap_or_default();
            if !self.made.iter().any(|(known, ..)| *known == id) {
                self.made.push((id, role, title));
            }
        }
    }

    /// Read what was added since the last look. A record longer than `whole` when first seen is
    /// read at its start and its end. One that cannot be read now is read at the next look.
    fn advance(&mut self, whole: u64) {
        // Most agents have ended, and a file that has not grown is not opened.
        if self.offset > 0 && fs::metadata(&self.path).is_ok_and(|meta| meta.len() == self.offset) {
            return;
        }
        let Ok(mut file) = File::open(&self.path) else { return };
        let Ok(meta) = file.metadata() else { return };
        let len = meta.len();
        // Written anew: read again from its start.
        if len < self.offset {
            *self = Self::new(self.kind, &self.path);
        }
        if len == self.offset {
            return;
        }
        // An Antigravity record names the agents it made anywhere in it, and is never very long.
        if self.offset == 0 && len > whole && self.kind != ProviderKind::Antigravity {
            let _ = lines(&mut file, 0, HEAD, |_, bytes| {
                self.take(bytes);
                self.prompt.is_empty() || (self.kind == ProviderKind::Codex && self.model.is_none())
            });
            self.skip = 0;
            self.steps = None;
            let mut size = TAIL;
            while self.offset == 0 && size <= MOST_TAIL * 2 {
                let from = len.saturating_sub(size);
                let mut first = from > 0;
                let mut any = false;
                let read = lines(&mut file, from, len, |_, bytes| {
                    // The first line of a tail is most often the end of one.
                    if !std::mem::take(&mut first) {
                        any = true;
                        self.take(bytes);
                    }
                    true
                });
                if any || from == 0 {
                    self.offset = read.unwrap_or(0);
                }
                size *= 8;
            }
            // One line longer than all of that: go on from the end.
            if self.offset == 0 {
                self.offset = len;
            }
        } else if let Ok(read) = lines(&mut file, self.offset, len, |_, bytes| {
            self.take(bytes);
            true
        }) {
            self.offset = read;
        }
        // Grok writes no times in what an agent says.
        if self.updated.is_none() || self.kind == ProviderKind::Grok {
            self.updated = changed(&meta);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Finding the agents of a session

/// One agent, or one workflow run that holds agents, as its provider's files name it.
#[derive(Clone, Default, Debug)]
struct Found {
    id: String,
    parent: Option<String>,
    group: bool,
    role: String,
    title: String,
    model: Option<String>,
    effort: Option<String>,
    path: Option<PathBuf>,
    /// The state the files beside the record give, and whether it stands over what the record says.
    state: Option<State>,
    firm: bool,
    started: Option<u64>,
    ended: Option<u64>,
    steps: Option<u32>,
}

// Small files read again only when they change.
#[derive(Default)]
struct Small(HashMap<PathBuf, (Option<SystemTime>, u64, Value)>);

impl Small {
    fn get<'a>(&'a mut self, path: &Path, read: impl FnOnce(&Path) -> Value) -> &'a Value {
        static NONE: Value = Value::Null;
        let Ok(meta) = fs::metadata(path) else { return &NONE };
        let stamp = (meta.modified().ok(), meta.len());
        let same = self.0.get(path).is_some_and(|(at, len, _)| (*at, *len) == stamp);
        if !same {
            self.0.insert(path.to_owned(), (stamp.0, stamp.1, read(path)));
        }
        &self.0[path].2
    }

    fn json(&mut self, path: &Path) -> &Value {
        self.get(path, |p| fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null))
    }
}

fn some(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

fn name_of(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or_default()
}

fn folder(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect()
}

fn claude_found(record: &Path, small: &mut Small) -> Vec<Found> {
    let root = record.with_extension("");
    let mut out: Vec<Found> = Vec::new();
    let mut open = VecDeque::from([(root.join("subagents"), 0usize)]);
    while let Some((dir, depth)) = open.pop_front() {
        let run = (dir.parent().map(name_of) == Some("workflows")).then(|| name_of(&dir).to_owned());
        // Which agents of a workflow have ended, and the names it gave them.
        let journal = match run {
            Some(_) => small.get(&dir.join("journal.jsonl"), workflow_journal).clone(),
            None => Value::Null,
        };
        if let Some(run) = &run {
            out.push(workflow(&root, run, small));
        }
        for path in folder(&dir) {
            let name = name_of(&path);
            if let Some(id) = name.strip_prefix("agent-").and_then(|n| n.strip_suffix(".meta.json")) {
                if out.len() >= MOST_AGENTS {
                    return out;
                }
                let record = dir.join(format!("agent-{id}.jsonl"));
                let meta = small.json(&path);
                let noted = &journal[id];
                let phase = word(meta, "workflowPhase");
                let title = [word(meta, "description"), word(noted, "label")].into_iter().find(|t| !t.is_empty()).unwrap_or_default();
                let journalled = match word(noted, "state") {
                    "result" => Some(State::Completed),
                    "failed" => Some(State::Failed),
                    _ => None,
                };
                // A record written to after the note that it had finished was taken up again.
                let finished = meta["finished"] == true && {
                    let at = |p: &Path| fs::metadata(p).ok().as_ref().and_then(changed).unwrap_or_default();
                    at(&record) <= at(&path) + 5
                };
                out.push(Found {
                    id: id.to_owned(),
                    parent: some(word(meta, "parentAgentId")).or_else(|| run.clone()),
                    role: if phase.is_empty() { word(meta, "agentType").to_owned() } else { phase.to_owned() },
                    title: title.to_owned(),
                    model: some(word(meta, "model")),
                    effort: some(word(meta, "effort")),
                    path: Some(record),
                    state: journalled.or(finished.then_some(State::Completed)),
                    firm: journalled.is_some(),
                    ..Found::default()
                });
            } else if depth < MOST_DEPTH && !name.contains('.') && path.is_dir() {
                open.push_back((path, depth + 1));
            }
        }
    }
    out
}

// Each agent's last word in a workflow's journal: `{ id: { state, label } }`.
fn workflow_journal(path: &Path) -> Value {
    let mut agents = Map::new();
    if let Ok(mut file) = File::open(path) {
        let len = file.metadata().map(|m| m.len()).unwrap_or_default();
        let _ = lines(&mut file, 0, len, |_, bytes| {
            if let Ok(said) = serde_json::from_slice::<Value>(bytes) {
                let id = word(&said, "agentId");
                if !id.is_empty() {
                    let kept = agents.entry(id.to_owned()).or_insert_with(|| json!({}));
                    kept["state"] = json!(word(&said, "type"));
                    if !word(&said, "label").is_empty() {
                        kept["label"] = json!(word(&said, "label"));
                    }
                }
            }
            true
        });
    }
    Value::Object(agents)
}

fn workflow(root: &Path, run: &str, small: &mut Small) -> Found {
    let kept = root.join("workflows");
    // Written when the run ends, with its results, of which only these are kept.
    let ended = small.get(&kept.join(format!("{run}.json")), |p| {
        let all: Value = fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        json!({ "name": all["workflowName"], "status": all["status"], "start": all["startTime"], "ms": all["durationMs"] })
    });
    let started = moment(&ended["start"]);
    let mut found = Found {
        id: run.to_owned(),
        group: true,
        role: "workflow".to_owned(),
        title: word(ended, "name").to_owned(),
        state: match word(ended, "status") {
            "" | "running" => None,
            "completed" => Some(State::Completed),
            "failed" | "error" => Some(State::Failed),
            _ => Some(State::Interrupted),
        },
        firm: true,
        started,
        ended: started.zip(ended["ms"].as_u64()).map(|(at, ms)| at + ms / 1000),
        ..Found::default()
    };
    if found.title.is_empty() {
        let end = format!("-{run}.js");
        let script = folder(&kept.join("scripts")).iter().find_map(|p| name_of(p).strip_suffix(&end).map(str::to_owned));
        found.title = script.unwrap_or_else(|| "Workflow".to_owned());
    }
    found
}

/// What the first line of a Codex rollout says of its thread.
#[derive(Clone, Debug)]
struct Head {
    id: String,
    parent: String,
    role: String,
    title: String,
    path: PathBuf,
}

/// The heads of the Codex rollouts looked at, by file name, which stays when a thread is archived.
/// Each file's first line is read once. None for a thread that no thread started.
#[derive(Default)]
struct Rollouts {
    heads: HashMap<String, Option<Head>>,
    listed: HashMap<PathBuf, (Instant, Vec<PathBuf>)>,
}

fn rollout_id(path: &Path) -> Option<String> {
    let stem = name_of(path).strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    (id.bytes().filter(|b| *b == b'-').count() == 4).then(|| id.to_owned())
}

fn rollout_day(path: &Path) -> Option<&str> {
    name_of(path).strip_prefix("rollout-")?.get(..10)
}

fn rollout_home(path: &Path) -> Option<PathBuf> {
    path.ancestors().find(|a| matches!(name_of(a), "sessions" | "archived_sessions"))?.parent().map(Path::to_owned)
}

impl Rollouts {
    fn list(&mut self, dir: PathBuf) -> Vec<PathBuf> {
        if let Some((at, files)) = self.listed.get(&dir) {
            if at.elapsed() < Duration::from_millis(900) {
                return files.clone();
            }
        }
        let files: Vec<PathBuf> = folder(&dir).into_iter().filter(|p| rollout_id(p).is_some()).collect();
        self.listed.insert(dir, (Instant::now(), files.clone()));
        files
    }

    // The rollouts begun on the days from `from` to `to`, both as 2026-12-20.
    fn between(&mut self, home: &Path, from: &str, to: &str) -> Vec<PathBuf> {
        let mut days = Vec::new();
        for year in folder(&home.join("sessions")) {
            for month in folder(&year) {
                let start = format!("{}-{}", name_of(&year), name_of(&month));
                if start.as_str() < from.get(..7).unwrap_or(from) || start.as_str() > to {
                    continue;
                }
                days.extend(folder(&month).into_iter().filter(|day| {
                    let day = format!("{start}-{}", name_of(day));
                    day.as_str() >= from && day.as_str() <= to
                }));
            }
        }
        let mut files: Vec<PathBuf> = days.into_iter().flat_map(|day| self.list(day)).collect();
        files.extend(self.list(home.join("archived_sessions")).into_iter().filter(|p| rollout_day(p).is_some_and(|d| d >= from && d <= to)));
        files
    }

    fn head(&mut self, path: &Path) -> Option<Head> {
        let name = name_of(path).to_owned();
        if let Some(known) = self.heads.get_mut(&name) {
            if let Some(head) = known {
                head.path = path.to_owned();
            }
            return known.clone();
        }
        let mut line = Value::Null;
        let mut file = File::open(path).ok()?;
        lines(&mut file, 0, 4 << 20, |_, bytes| {
            line = serde_json::from_slice(bytes).unwrap_or(Value::Bool(false));
            false
        })
        .ok()?;
        // Its first line is not all written yet.
        if line.is_null() {
            return None;
        }
        let p = &line["payload"];
        let spawn = &p["source"]["subagent"]["thread_spawn"];
        let parent = [word(p, "parent_thread_id"), word(spawn, "parent_thread_id")].into_iter().find(|t| !t.is_empty());
        let head = parent.map(|parent| {
            let either = |key: &str| [word(p, key), word(spawn, key)].into_iter().find(|t| !t.is_empty()).unwrap_or_default().to_owned();
            // An agent has a path such as /root/recovery_path, and a name such as Nash.
            let title = either("agent_path").rsplit('/').next().unwrap_or_default().replace('_', " ");
            let role = [either("agent_role"), either("agent_nickname")].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · ");
            let other = p["source"]["subagent"].as_str().or_else(|| p["source"]["subagent"]["other"].as_str());
            Head {
                id: word(p, "id").to_owned(),
                parent: parent.to_owned(),
                role: if role.is_empty() { other.unwrap_or("agent").to_owned() } else { role },
                title,
                path: path.to_owned(),
            }
        });
        self.heads.insert(name, head.clone());
        head
    }

    fn found(&mut self, record: &Path, live: bool) -> Vec<Found> {
        let (Some(root), Some(home), Some(from)) = (rollout_id(record), rollout_home(record), rollout_day(record)) else {
            return Vec::new();
        };
        let last = if live { now() } else { fs::metadata(record).ok().as_ref().and_then(changed).unwrap_or_else(now) };
        // Named for the local day here, and for another place's day under WSL: a day to spare.
        let to = history::day(last + 86_400);
        let mut by_parent: HashMap<String, Vec<Head>> = HashMap::new();
        for path in self.between(&home, from, &to) {
            if let Some(head) = self.head(&path) {
                by_parent.entry(head.parent.clone()).or_default().push(head);
            }
        }
        let mut out = Vec::new();
        let (mut open, mut seen) = (VecDeque::from([root.clone()]), HashSet::from([root.clone()]));
        while let Some(parent) = open.pop_front() {
            for head in by_parent.remove(&parent).unwrap_or_default() {
                if out.len() >= MOST_AGENTS || !seen.insert(head.id.clone()) {
                    continue;
                }
                open.push_back(head.id.clone());
                out.push(Found {
                    id: head.id,
                    parent: (parent != root).then(|| parent.clone()),
                    role: head.role,
                    title: head.title,
                    path: Some(head.path),
                    ..Found::default()
                });
            }
        }
        out
    }
}

fn grok_found(record: &Path, small: &mut Small) -> Vec<Found> {
    let Some(session) = (if record.is_dir() { Some(record) } else { record.parent() }) else { return Vec::new() };
    let Some(sessions) = session.parent().and_then(Path::parent) else { return Vec::new() };
    let mut out: Vec<Found> = Vec::new();
    let mut seen = HashSet::new();
    let mut open = VecDeque::from([(session.to_owned(), None::<String>)]);
    while let Some((dir, parent)) = open.pop_front() {
        for own in folder(&dir.join("subagents")) {
            let meta = small.json(&own.join("meta.json"));
            let id = some(word(meta, "child_session_id")).or_else(|| some(word(meta, "subagent_id"))).unwrap_or_else(|| name_of(&own).to_owned());
            if out.len() >= MOST_AGENTS || !seen.insert(id.clone()) {
                continue;
            }
            let state = match word(meta, "status") {
                "completed" => Some(State::Completed),
                "failed" | "error" => Some(State::Failed),
                "cancelled" | "canceled" | "interrupted" | "killed" => Some(State::Interrupted),
                _ => None,
            };
            let mut found = Found {
                id: id.clone(),
                parent: parent.clone(),
                role: word(meta, "subagent_type").to_owned(),
                title: word(meta, "description").to_owned(),
                model: some(word(meta, "effective_model_id")),
                state,
                firm: true,
                started: moment(&meta["started_at"]),
                ended: moment(&meta["completed_at"]),
                steps: meta["tool_calls"].as_u64().and_then(|n| u32::try_from(n).ok()),
                ..Found::default()
            };
            // Beside its parent's, or, when it works in another folder, under that folder's name.
            let beside = dir.parent().map(|d| d.join(&id)).filter(|d| d.is_dir());
            let child = beside.or_else(|| folder(sessions).into_iter().map(|d| d.join(&id)).find(|d| d.is_dir()));
            if let Some(child) = child {
                found.path = Some(child.join("chat_history.jsonl"));
                open.push_back((child, Some(id)));
            }
            out.push(found);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// The tree of one task

/// A task whose session's record is known, and whether that session is running.
#[derive(Clone, PartialEq, Debug)]
pub struct Source {
    pub task: u32,
    pub kind: ProviderKind,
    pub path: PathBuf,
    pub live: bool,
}

struct Tree {
    source: Source,
    records: HashMap<String, Record>,
    small: Small,
    // The agents as they were sent last, by id.
    sent: BTreeMap<String, Value>,
    read: bool,
}

impl Tree {
    fn new(source: Source) -> Self {
        Self { source, records: HashMap::new(), small: Small::default(), sent: BTreeMap::new(), read: false }
    }

    // An Antigravity conversation's agents, and theirs: each is named in the record of the one
    // that made it, so the records are read as they are found.
    fn agy_found(&mut self, whole: u64) -> Vec<Found> {
        let Some(brain) = self.source.path.ancestors().nth(4).map(Path::to_owned) else { return Vec::new() };
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut open = VecDeque::from([(String::new(), self.source.path.clone())]);
        while let Some((id, path)) = open.pop_front() {
            let record = self.records.entry(id.clone()).or_insert_with(|| Record::new(ProviderKind::Antigravity, &path));
            record.advance(whole);
            for (child, role, title) in &record.made {
                let Some(path) = brain.parent().and_then(|root| agy::transcript(root, child)) else { continue };
                if out.len() >= MOST_AGENTS || !seen.insert(child.clone()) {
                    continue;
                }
                open.push_back((child.clone(), path.clone()));
                out.push(Found { id: child.clone(), parent: some(&id), role: role.clone(), title: title.clone(), path: Some(path), ..Found::default() });
            }
        }
        out
    }

    /// Look at the files again: every agent as it is now, by id.
    fn look(&mut self, rollouts: &mut Rollouts) -> BTreeMap<String, Value> {
        let (kind, live) = (self.source.kind, self.source.live);
        let whole = if live { WHOLE_LIVE } else { WHOLE };
        let found = match kind {
            ProviderKind::Claude => claude_found(&self.source.path, &mut self.small),
            ProviderKind::Codex => rollouts.found(&self.source.path, live),
            ProviderKind::Grok => grok_found(&self.source.path, &mut self.small),
            ProviderKind::Antigravity => self.agy_found(whole),
        };
        self.read = true;
        let known: HashSet<String> = found.iter().map(|f| f.id.clone()).collect();
        let mut states: HashMap<String, State> = HashMap::new();
        for f in found.iter().filter(|f| !f.group) {
            let mut state = f.state.filter(|_| f.firm);
            if let Some(path) = &f.path {
                let record = self.records.entry(f.id.clone()).or_insert_with(|| Record::new(kind, path));
                record.path.clone_from(path);
                record.advance(whole);
                state = state.or_else(|| f.state.filter(|_| record.state == State::Running)).or(Some(record.state));
            }
            states.insert(f.id.clone(), state.unwrap_or_default());
        }
        // Nothing of an ended session is still at work.
        if !live {
            states.values_mut().filter(|s| **s == State::Running).for_each(|s| *s = State::Interrupted);
        }
        let parents: HashMap<&str, &str> = found.iter().filter_map(|f| Some((f.id.as_str(), f.parent.as_deref()?))).collect();
        let updated = |id: &str| self.records.get(id).and_then(|r| r.updated);
        // At work itself: it wrote something lately.
        let fresh: Vec<&str> = states
            .iter()
            .filter(|(id, s)| **s == State::Running && updated(id).is_none_or(|at| now().saturating_sub(at) < QUIET))
            .map(|(id, _)| id.as_str())
            .collect();
        // One that waits for an agent of its own is at work too, however long it has said nothing.
        let mut working: HashSet<&str> = fresh.iter().copied().collect();
        for id in fresh {
            let mut at = id;
            while let Some(parent) = parents.get(at) {
                if !working.insert(parent) {
                    break;
                }
                at = parent;
            }
        }
        let mut out = BTreeMap::new();
        for f in &found {
            let record = self.records.get(&f.id);
            let state = if f.group {
                f.state.unwrap_or(match (working.contains(f.id.as_str()), live) {
                    (true, _) => State::Running,
                    (false, true) => State::Quiet,
                    (false, false) => State::Interrupted,
                })
            } else {
                match states[&f.id] {
                    State::Running if !working.contains(f.id.as_str()) => State::Quiet,
                    state => state,
                }
            };
            let done = !matches!(state, State::Running | State::Quiet);
            let title = [f.title.as_str(), record.map(|r| r.prompt.as_str()).unwrap_or_default(), &f.role].into_iter().find(|t| !t.is_empty()).unwrap_or("Agent");
            out.insert(
                f.id.clone(),
                json!({
                    "id": f.id,
                    // A parent whose record is gone leaves its agents under the task itself.
                    "parent": f.parent.as_ref().filter(|p| known.contains(*p)),
                    "group": f.group,
                    "provider": match kind { ProviderKind::Claude => "claude", ProviderKind::Codex => "codex", ProviderKind::Grok => "grok", ProviderKind::Antigravity => "antigravity" },
                    "role": f.role,
                    "title": first_line(title, 160),
                    // The model that answered, where the record names it, over the one asked for.
                    "model": record.and_then(|r| r.model.clone()).or_else(|| f.model.clone()),
                    "effort": f.effort.clone().or_else(|| record.and_then(|r| r.effort.clone())),
                    "state": state.word(),
                    "doing": record.map(|r| r.doing.as_str()).unwrap_or_default(),
                    "steps": f.steps.or_else(|| record.and_then(|r| r.steps)),
                    "started": f.started.or_else(|| record.and_then(|r| r.started)),
                    "updated": record.and_then(|r| r.updated),
                    "ended": if done { f.ended.or_else(|| record.and_then(|r| r.updated)) } else { None },
                    // Whether there is a record to read.
                    "record": f.path.is_some(),
                }),
            );
        }
        out
    }

    /// What changed since the last time, as the feed sends it. None when nothing did.
    fn news(&mut self, rollouts: &mut Rollouts, again: bool) -> Option<Value> {
        let all = self.look(rollouts);
        let reset = again || self.sent.is_empty();
        let news: Vec<&Value> = all.iter().filter(|(id, agent)| reset || self.sent.get(*id) != Some(agent)).map(|(_, agent)| agent).collect();
        let gone: Vec<&String> = self.sent.keys().filter(|id| !all.contains_key(*id)).collect();
        let line = (!news.is_empty() || !gone.is_empty() || (again && !self.sent.is_empty()))
            .then(|| json!({ "id": self.source.task, "reset": reset, "agents": news, "gone": gone }));
        self.sent = all;
        line
    }

    fn record_of(&self, agent: &str) -> Option<PathBuf> {
        let path = &self.records.get(agent)?.path;
        // Antigravity keeps a second record, in which no answer is shortened.
        let full = path.with_file_name("transcript_full.jsonl");
        Some(if self.source.kind == ProviderKind::Antigravity && full.is_file() { full } else { path.clone() })
    }
}

// ---------------------------------------------------------------------------------------------
// Where a task's session keeps its record

fn sign_in_dir(account: &str, provider: &str, own: &str, variable: &str) -> Option<PathBuf> {
    if !account.is_empty() {
        if let Some(dir) = home::account(account, provider).ok().map(|a| a.dir).filter(|d| !d.is_empty()) {
            return Some(PathBuf::from(dir));
        }
    } else if let Some(dir) = std::env::var_os(variable).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    home::user().ok().map(|user| user.join(own))
}

/// The record of a task's session: the one its provider's hook named or that Claude Code keeps
/// (`session::transcript`), or else, for a provider that names none, the one that carries the
/// conversation's own id.
fn record(db: &Board, id: u32) -> Option<(ProviderKind, PathBuf)> {
    if let Some((kind, path)) = session::transcript(db, id).filter(|(_, path)| path.exists()) {
        return Some((kind, path));
    }
    let (provider, conversation, account, _) = db.transcript_source(id).ok()??;
    let kind = ProviderKind::of(&provider)?;
    if conversation.is_empty() || !conversation.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return None;
    }
    let path = match kind {
        ProviderKind::Claude => None,
        ProviderKind::Antigravity => [agy::store(), agy::panel_store()].into_iter().flatten().filter_map(|root| agy::transcript(&root, &conversation)).find(|p| p.is_file()),
        ProviderKind::Grok => folder(&sign_in_dir(&account, "grok", ".grok", "GROK_HOME")?.join("sessions"))
            .into_iter()
            .map(|cwd| cwd.join(&conversation))
            .find(|dir| dir.is_dir())
            .map(|dir| dir.join("chat_history.jsonl")),
        ProviderKind::Codex => {
            let home = sign_in_dir(&account, "codex", ".codex", "CODEX_HOME")?;
            // A thread's id begins with the time it was made, which gives the day's folder.
            let made = u64::from_str_radix(&conversation.replace('-', "").get(..12)?.to_owned(), 16).ok()? / 1000;
            let own = |p: &PathBuf| rollout_id(p).as_deref() == Some(conversation.as_str());
            let days = [made.checked_sub(86_400)?, made, made + 86_400].map(|at| home.join("sessions").join(history::day(at).replace('-', "/")));
            days.iter().flat_map(|day| folder(day)).find(own).or_else(|| folder(&home.join("archived_sessions")).into_iter().find(own))
        }
    }?;
    Some((kind, path))
}

/// Keeps what was worked out for each task, so that only one that changed is looked up again.
#[derive(Default)]
pub struct Sources {
    // Session, attempt and last change of a task, and where its record is.
    kept: HashMap<u32, (String, u32, i64, Option<(ProviderKind, PathBuf)>)>,
    last: Vec<Source>,
}

impl Sources {
    /// Every task of the board with a session's record, the running ones first and then the
    /// newest, when that differs from the last time.
    pub fn changed(&mut self, db: &Board, board: &Snapshot) -> Option<Vec<Source>> {
        self.kept.retain(|id, _| board.tasks.iter().any(|t| t.id == *id));
        let mut all = Vec::new();
        for t in board.tasks.iter().filter(|t| !t.provider.is_empty() && t.attempt > 0) {
            // One whose terminal went away may still have its program at work.
            let live = matches!(t.state.as_str(), "starting" | "running" | "interrupted");
            let same = self.kept.get(&t.id).is_some_and(|(session, attempt, updated, found)| {
                *session == t.session && *attempt == t.attempt && (found.is_some() || (!live && *updated == t.updated))
            });
            if !same {
                self.kept.insert(t.id, (t.session.clone(), t.attempt, t.updated, record(db, t.id)));
            }
            if let Some((kind, path)) = &self.kept[&t.id].3 {
                all.push((!live, std::cmp::Reverse(t.updated), Source { task: t.id, kind: *kind, path: path.clone(), live }));
            }
        }
        all.sort_by_key(|(rest, newest, _)| (*rest, *newest));
        let mut all: Vec<Source> = all.into_iter().map(|(.., source)| source).collect();
        // The order decides only who is read first, so a new order alone is no change.
        let mut plain = all.clone();
        plain.sort_by_key(|s| s.task);
        if plain == self.last {
            return None;
        }
        self.last = plain;
        all.dedup_by_key(|s| s.task);
        Some(all)
    }
}

// ---------------------------------------------------------------------------------------------
// Reading one agent's record for a client

struct Page {
    entries: Vec<Value>,
    // Where the first line read starts, and whether there is nothing before it.
    start: u64,
    whole: bool,
    // Where the next line will start.
    next: u64,
}

fn shown(at: u64, i: usize, e: &Entry, all: bool) -> Value {
    let size = e.text.chars().count();
    let cut = !all && size > CLIP;
    let mut out = json!({ "o": at, "i": i, "at": e.at, "kind": e.kind, "text": if cut { e.text.chars().take(CLIP).collect() } else { e.text.clone() } });
    for (key, value) in [("name", &e.name), ("call", &e.call)] {
        if !value.is_empty() {
            out[key] = json!(value);
        }
    }
    if cut {
        out["size"] = json!(size);
    }
    if e.error {
        out["error"] = json!(true);
    }
    out
}

// Where an agent's own part of its record starts: after what a forked Codex thread took over.
fn own_start(kind: ProviderKind, file: &mut File, len: u64) -> u64 {
    if kind != ProviderKind::Codex {
        return 0;
    }
    let (mut left, mut first) = (0, true);
    lines(file, 0, len, |_, bytes| {
        if std::mem::take(&mut first) {
            left = read_line(kind, bytes).inherited.unwrap_or(0);
        }
        left = left.saturating_sub(1);
        left > 0
    })
    .ok()
    .filter(|_| !first)
    .unwrap_or(0)
}

/// The last `PAGE` entries or so that end before `end`, or the record's last ones.
fn page(kind: ProviderKind, path: &Path, end: Option<u64>, begins: Option<u64>) -> Result<Page> {
    let mut file = File::open(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let len = file.metadata()?.len();
    let begins = begins.unwrap_or_else(|| own_start(kind, &mut file, len));
    let end = end.unwrap_or(len).min(len);
    let mut size = 512 << 10;
    loop {
        let from = end.saturating_sub(size).max(begins);
        let mut part = from > begins;
        let (mut entries, mut start) = (Vec::new(), end);
        let next = lines(&mut file, from, end, |at, bytes| {
            if !std::mem::take(&mut part) {
                start = start.min(at);
                entries.extend(read_line(kind, bytes).entries.iter().enumerate().map(|(i, e)| shown(at, i, e, false)));
            }
            true
        })?;
        if entries.len() >= PAGE || from == begins || size > MOST_TAIL {
            return Ok(Page { entries, start, whole: from == begins, next });
        }
        size *= 4;
    }
}

// A record a client reads, and how far it has been sent.
struct Open {
    task: u32,
    agent: String,
    kind: ProviderKind,
    path: PathBuf,
    begins: u64,
    offset: u64,
}

impl Open {
    fn line(&self, how: &str, more: Value) -> Value {
        let mut out = json!({ "id": self.task, "agent": self.agent, "how": how });
        for (key, value) in more.as_object().into_iter().flatten() {
            out[key] = value.clone();
        }
        out
    }

    fn start(&mut self) -> Value {
        if let Ok(mut file) = File::open(&self.path) {
            let len = file.metadata().map(|m| m.len()).unwrap_or_default();
            self.begins = own_start(self.kind, &mut file, len);
        }
        match page(self.kind, &self.path, None, Some(self.begins)) {
            Ok(page) => {
                self.offset = page.next;
                self.line("start", json!({ "entries": page.entries, "from": page.start, "whole": page.whole, "path": self.path }))
            }
            Err(e) => self.line("start", json!({ "entries": [], "from": 0, "whole": true, "error": format!("{e:#}") })),
        }
    }

    // What was added since.
    fn more(&mut self) -> Option<Value> {
        let mut file = File::open(&self.path).ok()?;
        let len = file.metadata().ok()?.len();
        if len < self.offset {
            return Some(self.start());
        }
        if len == self.offset {
            return None;
        }
        let mut entries = Vec::new();
        self.offset = lines(&mut file, self.offset, len, |at, bytes| {
            entries.extend(read_line(self.kind, bytes).entries.iter().enumerate().map(|(i, e)| shown(at, i, e, false)));
            true
        })
        .ok()?;
        (!entries.is_empty()).then(|| self.line("more", json!({ "entries": entries })))
    }
}

// ---------------------------------------------------------------------------------------------
// The thread the feed keeps

/// What a client asks of the reader.
pub enum Ask {
    Sources(Vec<Source>),
    /// The records shown now, by task and agent. Each is sent from its last page on.
    Open(Vec<(u32, String)>),
    /// The page before the one that starts at this place.
    Before(u32, String, u64),
    /// All of one entry that was sent cut: the place of its line, and which it is there.
    Entry(u32, String, u64, usize),
    /// Send everything again.
    Again,
}

/// Start the reader. It ends when `Sender` is dropped. What it says is a feed line's type and body.
pub fn watch() -> (Sender<Ask>, Receiver<(&'static str, Value)>) {
    let (ask, asked) = mpsc::channel();
    let (tell, told) = mpsc::channel();
    thread::spawn(move || read(&asked, &tell));
    (ask, told)
}

fn read(asked: &Receiver<Ask>, tell: &Sender<(&'static str, Value)>) {
    let mut trees: Vec<Tree> = Vec::new();
    let mut rollouts = Rollouts::default();
    let mut open: Vec<Open> = Vec::new();
    let mut wanted: Vec<(u32, String)> = Vec::new();
    let mut again = false;
    let mut next = Instant::now();
    loop {
        // Trees not read yet are read one after another, with a look at what is asked in between.
        let idle = trees.iter().all(|t| t.read);
        let first = match asked.recv_timeout(Duration::from_millis(if idle { 250 } else { 1 })) {
            Ok(ask) => Some(ask),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        for ask in first.into_iter().chain(asked.try_iter()) {
            match ask {
                Ask::Sources(sources) => {
                    let mut kept: HashMap<u32, Tree> = trees.drain(..).map(|t| (t.source.task, t)).collect();
                    trees = sources
                        .into_iter()
                        .map(|source| match kept.remove(&source.task) {
                            Some(mut tree) if tree.source.path == source.path => {
                                // A session that has just ended is read once more.
                                tree.read &= tree.source.live == source.live;
                                tree.source = source;
                                tree
                            }
                            old => {
                                let mut tree = Tree::new(source);
                                // Its agents were another session's: they go when it is read.
                                tree.sent = old.map(|t| t.sent).unwrap_or_default();
                                tree
                            }
                        })
                        .collect();
                    // A task that has gone, or has no session any more, has no agents.
                    for (id, tree) in kept {
                        if !tree.sent.is_empty() && tell.send(("agents", json!({ "id": id, "reset": true, "agents": [], "gone": [] }))).is_err() {
                            return;
                        }
                    }
                }
                Ask::Open(list) => {
                    open.clear();
                    wanted = list;
                    wanted.truncate(MOST_OPEN);
                }
                Ask::Before(task, agent, before) => {
                    if let Some(o) = open.iter().find(|o| o.task == task && o.agent == agent) {
                        let line = match page(o.kind, &o.path, Some(before), Some(o.begins)) {
                            Ok(p) => o.line("before", json!({ "entries": p.entries, "from": p.start, "whole": p.whole, "before": before })),
                            Err(e) => o.line("before", json!({ "entries": [], "from": before, "whole": false, "before": before, "error": format!("{e:#}") })),
                        };
                        if tell.send(("agent_log", line)).is_err() {
                            return;
                        }
                    }
                }
                Ask::Entry(task, agent, at, i) => {
                    if let Some(o) = open.iter().find(|o| o.task == task && o.agent == agent) {
                        let mut found = Value::Null;
                        if let Ok(mut file) = File::open(&o.path) {
                            let _ = lines(&mut file, at, u64::MAX, |_, bytes| {
                                found = read_line(o.kind, bytes).entries.get(i).map(|e| shown(at, i, e, true)).unwrap_or(Value::Null);
                                false
                            });
                        }
                        if tell.send(("agent_log", o.line("entry", json!({ "entries": [found] })))).is_err() {
                            return;
                        }
                    }
                }
                Ask::Again => again = true,
            }
        }
        // A record is opened once its agent is known, which for a card just opened is a moment later.
        wanted.retain(|(task, agent)| {
            let Some(tree) = trees.iter().find(|t| t.source.task == *task) else { return true };
            let Some(path) = tree.record_of(agent) else { return true };
            let mut o = Open { task: *task, agent: agent.clone(), kind: tree.source.kind, path, begins: 0, offset: 0 };
            let _ = tell.send(("agent_log", o.start()));
            open.push(o);
            false
        });
        for o in &mut open {
            if let Some(line) = o.more() {
                if tell.send(("agent_log", line)).is_err() {
                    return;
                }
            }
        }
        let due = Instant::now() >= next;
        let looked = Instant::now();
        let mut one = false;
        for tree in &mut trees {
            let fresh = !tree.read && !one;
            one |= fresh;
            if fresh || again || (due && tree.source.live && tree.read) {
                if let Some(line) = tree.news(&mut rollouts, again) {
                    if tell.send(("agents", line)).is_err() {
                        return;
                    }
                }
            }
        }
        again = false;
        if due {
            // Never at it more than a fifth of the time, however many agents there are.
            next = Instant::now() + (looked.elapsed() * 4).max(Duration::from_secs(1));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// One look, for a command

/// The agents of a task's session as they are now, each after the one that started it, with its
/// `depth`. Empty for a task whose session keeps no record that can be read.
pub fn list(db: &Board, id: u32, live: bool) -> Vec<Value> {
    let Some((kind, path)) = record(db, id) else { return Vec::new() };
    let mut all: Vec<Value> = Tree::new(Source { task: id, kind, path, live }).look(&mut Rollouts::default()).into_values().collect();
    all.sort_by_key(|a| (a["started"].as_u64().unwrap_or(u64::MAX), word(a, "id").to_owned()));
    fn under(all: &[Value], parent: Option<&str>, depth: usize, out: &mut Vec<Value>) {
        for a in all.iter().filter(|a| a["parent"].as_str() == parent) {
            let mut a = a.clone();
            a["depth"] = json!(depth);
            let id = word(&a, "id").to_owned();
            out.push(a);
            if out.len() <= all.len() {
                under(all, Some(&id), depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    under(&all, None, 0, &mut out);
    out
}

/// What `entomatica agents` prints: the tree of a task, its subtasks and all their agents, or all
/// that one agent's record says.
pub fn told(db: &mut Board, id: u32, agent: Option<&str>, as_json: bool) -> Result<String> {
    let live = |state: &str| matches!(state, "starting" | "running" | "interrupted");
    if let Some(agent) = agent {
        let on = live(&db.task(id)?.state);
        let entries = log(db, id, on, agent)?;
        if as_json {
            let all: Vec<Value> = entries
                .iter()
                .map(|e| json!({ "at": e.at, "kind": e.kind, "name": e.name, "text": e.text, "call": e.call, "error": e.error }))
                .collect();
            return Ok(serde_json::to_string(&all)? + "\n");
        }
        let mut out = String::new();
        for e in entries {
            let at = e.at.map(|at| history::local(at, "%H:%M:%S ")).unwrap_or_default();
            let head = [e.kind, &e.name].into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
            out.push_str(&format!("{at}{head}{}\n", if e.error { " (failed)" } else { "" }));
            for line in e.text.lines() {
                out.push_str(&format!("  {line}\n"));
            }
        }
        return Ok(plain(&out));
    }
    let board = db.snapshot()?;
    let mut rows: Vec<Value> = Vec::new();
    // The task itself, its agents, then each subtask in the same way.
    let mut open = vec![(id, 0usize)];
    let mut seen = HashSet::new();
    while let Some((id, depth)) = open.pop() {
        let Some(t) = board.tasks.iter().find(|t| t.id == id).filter(|_| seen.insert(id)) else { continue };
        rows.push(json!({ "task": t.id, "depth": depth, "title": t.title, "state": t.state, "provider": t.provider, "model": t.model, "doing": t.line }));
        for mut a in list(db, id, live(&t.state)) {
            a["task"] = json!(id);
            a["depth"] = json!(depth as u64 + 1 + a["depth"].as_u64().unwrap_or(0));
            rows.push(a);
        }
        open.extend(board.tasks.iter().rev().filter(|k| k.parent == Some(id)).map(|k| (k.id, depth + 1)));
    }
    anyhow::ensure!(!rows.is_empty(), "Unknown task #{id}");
    if as_json {
        return Ok(serde_json::to_string(&rows)? + "\n");
    }
    let mut out = String::new();
    for row in &rows {
        let pad = "  ".repeat(row["depth"].as_u64().unwrap_or(0) as usize);
        let name = match row.get("id") {
            Some(agent) => agent.as_str().unwrap_or_default().to_owned(),
            None => format!("#{}", row["task"]),
        };
        let steps = row["steps"].as_u64().map(|n| format!("{n} steps")).unwrap_or_default();
        let facts = [word(row, "state"), word(row, "role"), word(row, "model"), &steps].into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(", ");
        out.push_str(&format!("{pad}{name}  {}  ({facts})\n", word(row, "title")));
        if matches!(word(row, "state"), "running" | "quiet") && !word(row, "doing").is_empty() {
            out.push_str(&format!("{pad}  {}\n", first_line(word(row, "doing"), 120)));
        }
    }
    Ok(plain(&out))
}

// A record may hold a terminal's own control codes, which must not reach the reader's terminal.
fn plain(text: &str) -> String {
    text.chars().filter(|c| matches!(c, '\n' | '\t') || !c.is_control()).collect()
}

/// All of one agent's record, in order. `agent` is its id, or the start of it that no other has.
pub fn log(db: &Board, id: u32, live: bool, agent: &str) -> Result<Vec<Entry>> {
    let (kind, path) = record(db, id).with_context(|| format!("#{id} has no session record to read"))?;
    let mut tree = Tree::new(Source { task: id, kind, path, live });
    let all = tree.look(&mut Rollouts::default());
    let mut hits = all.keys().filter(|k| k.starts_with(agent));
    let found = match (hits.next(), hits.next()) {
        (Some(one), None) => one.clone(),
        (Some(_), Some(_)) if all.contains_key(agent) => agent.to_owned(),
        (Some(_), Some(_)) => anyhow::bail!("More than one agent of #{id} starts with {agent}"),
        _ => anyhow::bail!("#{id} has no agent {agent}. See  entomatica agents {id}"),
    };
    let path = tree.record_of(&found).with_context(|| format!("{found} keeps no record of its own"))?;
    let mut file = File::open(&path).with_context(|| format!("Cannot read {}", path.display()))?;
    let len = file.metadata()?.len();
    let begins = own_start(kind, &mut file, len);
    let mut out = Vec::new();
    lines(&mut file, begins, len, |_, bytes| {
        out.extend(read_line(kind, bytes).entries);
        true
    })?;
    Ok(out)
}
