//! `entomatica-codex`: the program the Codex extension (`openai.chatgpt`) runs in place of `codex`
//! when its `chatgpt.cliExecutable` setting names it. The extension starts it straight from its
//! window's extension host, as `<program> -c ... app-server --analytics-default-enabled`, and
//! talks JSON-RPC to it, one message a line. This starts the real `codex` with the same words and
//! passes every line both ways, unchanged and whole, one of them late (below). Beside that it
//! serves the window's board owners (`panel ID` for a Codex task) on a local endpoint only this
//! user can use: they add their own requests to the same server, and the answers to those are held
//! back from the extension.
//! Any other start (`--version`, `login` and the like) runs the real `codex` and nothing more.
//!
//! What it does follows `wrapper/entomatical-codex.js` and
//! `wrapper/relay-core.js` from r-spring/entomatical `development/entomatica` at
//! `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee` (GNU GPL version 3, by its LICENSE file): the real program named in a file of the user's own folder or
//! found on PATH, the pass-through for every other start, lines of up to 64 MiB passed whole and a
//! longer one passed in pieces, the endpoint named by the window (the relay's parent process) and
//! guarded by a secret kept in a per-user file, only this relay's own endpoint file removed when it
//! ends, the extension's `initialize` answered before the board is told the server is ready, the
//! answers to the owners' own requests (ids that begin `ento-`) held back, and the extension's
//! traffic still passing when the relay's own part fails. Changed from there: the code is new; the
//! file that names the real program and the endpoint are in Entomatica's own folder
//! (`ENTOMATICA_HOME`, by default `~/.entomatica`), never the original app's; the secret is a
//! token the owner sends first on both systems and the endpoint is a named pipe on Windows and a
//! socket file in a private folder elsewhere; owners are sent only what they need (the server's
//! answers to them, its notices of turns, questions, goal updates and closings, and which thread each of the
//! extension's requests names), never the extension's own lines; and an owner may only ask, never
//! answer: a line that is not one of the allowed requests is refused, so no approval or question is
//! ever answered from here.
//!
//! One line of the extension's is passed on late: the lookup it titles a conversation's tab with.
//! It asks once, as the tab opens, and the server does not list a thread before its first message,
//! which a board task's tab is opened ahead of. For a thread an owner started, that lookup goes to
//! the server, unchanged, once the first message is in. The original app reopens the tab instead
//! (`reopenInCodex` in `src/extension.ts`); this is new code.
//!
//! The original app's relay (`entomatical-codex`) may run this one as its Codex: when it takes the
//! setting back, it keeps the program the setting named and runs that. Both then serve the window.
//! So the window is found above that relay, and an answer is held back only when an owner here asked:
//! the original app's requests are marked `ento-` as well, and their answers are its own.
//!
//! Goal mode notice passthrough and structured extraction (F195) follow
//! `wrapper/entomatical-codex.js` and
//! `tools/codex-panel-bridge.cjs` from r-spring/entomatical
//! `development/entomatica` at `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee` (GNU GPL version 3, by
//! its LICENSE file). The code is new.
use crate::{home, program, wire, wrap};
use anyhow::{bail, ensure, Context, Result};
use interprocess::local_socket::{prelude::*, ListenerOptions, Stream};
#[cfg(unix)]
use interprocess::local_socket::GenericFilePath;
#[cfg(windows)]
use interprocess::local_socket::GenericNamespaced;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, ExitCode, Stdio};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// The file in Entomatica's own folder whose first line is the full path of the real `codex`.
pub const NAMES: &str = "codex-program";
/// The folder in Entomatica's own folder where each relay says where it serves its window.
pub const FOLDER: &str = "codex-relay";
/// How the ids of the owners' own requests begin. The extension's ids are numbers.
pub const MARK: &str = "ento-";
/// The original app's relay, as its program or its script is named.
const THEIRS: &str = "entomatical-codex";
/// Pre-quoted prefix for scanning JSON lines without per-line allocation.
const MARK_QUOTED: &str = "\"ento-";
/// Budget keys refused in `thread/goal/set`: the relay never overrides Codex's own goal budgets.
const BUDGET_KEYS: [&str; 7] = [
    "tokenBudget",
    "token_budget",
    "budget",
    "maxTokens",
    "max_tokens",
    "timeBudget",
    "time_budget",
];
/// The longest line passed whole. A longer one is passed on in pieces, and only looked at for
/// nothing.
const LONGEST: usize = 64 << 20;
/// The longest line of the server's that is looked into for what an owner wants to know.
const LOOKED: usize = 4 << 20;
/// The longest line an owner may send.
const OWNER_LINE: u64 = 16 << 20;
/// How the ids of the extension host's own requests begin. It puts no time limit on these, as it
/// does on its panels' requests.
const HOST_MARK: &str = "extension-request:";
/// How many lines an owner that stops reading may fall behind before it is let go. The
/// extension's traffic never waits for an owner.
const BEHIND: usize = 4096;
/// What an owner may ask of the server. Nothing else, and never an answer.
const ASKS: [&str; 6] = [
    "thread/start",
    "thread/name/set",
    "turn/start",
    "turn/interrupt",
    "thread/goal/get",
    "thread/goal/set",
];
/// The server's messages an owner is sent, besides the answers to its own requests: the
/// notices of a turn, of a question to the person, of a thread's goal state and of a thread that
/// closed. Matched as text before a line is read as JSON.
const NOTICES: [&str; 16] = [
    "\"turn/started\"",
    "\"turn/completed\"",
    "\"serverRequest/resolved\"",
    "\"thread/closed\"",
    "\"thread/status/changed\"",
    "\"thread/goal/updated\"",
    "\"thread/goal/cleared\"",
    "/requestApproval\"",
    "\"item/tool/requestUserInput\"",
    "\"item/tool/requestOptionPicker\"",
    "\"item/tool/requestSetupCodexContextPicker\"",
    "\"item/plan/requestImplementation\"",
    "\"mcpServer/elicitation/request\"",
    "\"execCommandApproval\"",
    "\"applyPatchApproval\"",
    "\"agentMessage\"",
];

/// Native Codex Goal mode state & budget snapshot (F195), extracted from `thread/goal/updated`
/// notifications or `thread/goal/get` / `thread/goal/set` results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalState {
    #[serde(rename = "threadId")]
    pub thread_id: String,
    pub objective: String,
    pub status: String,
    #[serde(rename = "tokensUsed")]
    pub tokens_used: u64,
    #[serde(rename = "timeUsedSeconds")]
    pub time_used_seconds: u64,
    #[serde(rename = "tokenBudget", skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<u64>,
}

/// A Goal mode notification from the Codex app-server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalEvent {
    Updated(GoalState),
    Cleared { thread_id: String },
}

fn comma_u64(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        let rem = digits.len() - i;
        if i > 0 && rem % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn number_u64(value: &Value) -> Option<u64> {
    if let Some(n) = value.as_u64() {
        return Some(n);
    }
    let f = value.as_f64()?;
    if f.is_finite() && f >= 0.0 && f <= u64::MAX as f64 {
        Some(f.round() as u64)
    } else {
        None
    }
}

fn u64_field(object: &Value, names: &[&str]) -> Option<u64> {
    names.iter().find_map(|name| object.get(*name).and_then(number_u64))
}

pub(crate) fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let n = needle.as_bytes();
    haystack.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn contains_budget_key(value: &Value, in_budget: bool) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, child)| {
            BUDGET_KEYS.iter().any(|k| key.eq_ignore_ascii_case(k))
                || (in_budget
                    && (key.eq_ignore_ascii_case("tokens") || key.eq_ignore_ascii_case("limit")))
                || contains_budget_key(child, in_budget || key.eq_ignore_ascii_case("budget"))
        }),
        Value::Array(items) => items.iter().any(|item| contains_budget_key(item, in_budget)),
        _ => false,
    }
}

/// Whether `thread/goal/set` params contain any budget override key at any nesting depth
/// (case-insensitive against `BUDGET_KEYS`, plus `tokens`/`limit` under any `budget` object).
pub fn has_budget_override(params: &Value) -> bool {
    contains_budget_key(params, false)
}

impl GoalState {
    /// Human label matching F195 status wording.
    pub fn status_label(&self) -> &'static str {
        match self.status.as_str() {
            "active" => "Goal active",
            "paused" => "Goal paused",
            "blocked" | "stalled" => "Goal blocked",
            "complete" => "Goal complete",
            other if contains_ascii_ci(other, "limited") => "Goal limited",
            _ => "Goal unavailable",
        }
    }

    /// Whether this goal state needs the user's attention between turns.
    pub fn needs_attention(&self) -> bool {
        matches!(self.status.as_str(), "paused" | "blocked" | "stalled")
            || contains_ascii_ci(&self.status, "limited")
    }

    /// Whether the user can resume this goal from a paused/blocked/stalled state.
    pub fn is_resumable(&self) -> bool {
        matches!(self.status.as_str(), "paused" | "blocked" | "stalled")
    }

    /// Percentage of the configured token budget consumed (0..=100), when a positive budget is set.
    pub fn budget_percent(&self) -> Option<u8> {
        let budget = self.token_budget.filter(|b| *b > 0)?;
        let pct = (u128::from(self.tokens_used).saturating_mul(100) + u128::from(budget) / 2)
            / u128::from(budget);
        Some(pct.min(100) as u8)
    }

    /// Tokens remaining in the configured positive token budget (saturating at 0).
    pub fn budget_remaining(&self) -> Option<u64> {
        self.token_budget.filter(|b| *b > 0).map(|budget| budget.saturating_sub(self.tokens_used))
    }

    /// Whether token usage has reached or exceeded a configured positive budget.
    pub fn budget_exceeded(&self) -> bool {
        self.token_budget.is_some_and(|budget| budget > 0 && self.tokens_used >= budget)
    }

    /// Compact elapsed duration label (`{}s`, `{}m`, `{}h`).
    pub fn elapsed_label(&self) -> String {
        let s = self.time_used_seconds;
        if s < 60 {
            format!("{s}s")
        } else if s < 3600 {
            format!("{}m", s / 60)
        } else {
            format!("{}h", s / 3600)
        }
    }

    /// Compact token usage / budget label (`{} tokens` or `{} / {} tokens`).
    pub fn tokens_label(&self) -> String {
        match self.token_budget.filter(|b| *b > 0) {
            Some(budget) => format!("{} / {} tokens", comma_u64(self.tokens_used), comma_u64(budget)),
            None if self.tokens_used > 0 => format!("{} tokens", comma_u64(self.tokens_used)),
            None => String::new(),
        }
    }

    /// Compact single-line status summary for board lines and facts.
    pub fn summary(&self) -> String {
        let mut parts = vec![self.status_label().to_owned(), self.elapsed_label()];
        let tokens = self.tokens_label();
        if !tokens.is_empty() {
            parts.push(tokens);
        }
        parts.join(" · ")
    }

    /// Structured JSON representation persisted in the task's `codex.goal` fact and emitted to the
    /// editor window.
    pub fn to_fact_json(&self) -> Value {
        let mut obj = json!({
            "threadId": self.thread_id,
            "objective": self.objective,
            "status": self.status,
            "label": self.status_label(),
            "tokensUsed": self.tokens_used,
            "timeUsedSeconds": self.time_used_seconds,
            "needsAttention": self.needs_attention(),
            "summary": self.summary(),
        });
        if let Some(budget) = self.token_budget {
            obj["tokenBudget"] = json!(budget);
        }
        if let Some(pct) = self.budget_percent() {
            obj["budgetPercent"] = json!(pct);
        }
        if let Some(rem) = self.budget_remaining() {
            obj["budgetRemaining"] = json!(rem);
        }
        if self.budget_exceeded() {
            obj["budgetExceeded"] = json!(true);
        }
        obj
    }
}

fn parse_goal_object(expected_thread: Option<&str>, goal: &Value) -> Option<GoalState> {
    if !goal.is_object() {
        return None;
    }
    let goal_tid = goal
        .get("threadId")
        .or_else(|| goal.get("thread_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if let (Some(expected), Some(actual)) = (expected_thread, goal_tid) {
        if expected != actual {
            return None;
        }
    }
    let thread_id = goal_tid.or(expected_thread)?.to_owned();
    let objective = goal.get("objective").and_then(Value::as_str)?.to_owned();
    let status = goal
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let tokens_used = u64_field(goal, &["tokensUsed", "tokens_used"]).unwrap_or(0);
    let time_used_seconds = u64_field(goal, &["timeUsedSeconds", "time_used_seconds"]).unwrap_or(0);
    let token_budget = u64_field(goal, &["tokenBudget", "token_budget"]).or_else(|| {
        goal.get("budget")
            .and_then(|b| u64_field(b, &["tokenBudget", "token_budget", "tokens", "limit"]))
    });
    Some(GoalState {
        thread_id,
        objective,
        status,
        tokens_used,
        time_used_seconds,
        token_budget,
    })
}

/// Extract a structured Goal mode notification (`thread/goal/updated` or `thread/goal/cleared`)
/// from a Codex app-server JSON-RPC message. Returns `None` for any other message or malformed
/// payload.
pub fn extract_goal_event(server_message: &Value) -> Option<GoalEvent> {
    let method = server_message.get("method")?.as_str()?;
    let params = server_message.get("params")?;
    let param_tid = params
        .get("threadId")
        .or_else(|| params.get("thread_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    match method {
        "thread/goal/cleared" => Some(GoalEvent::Cleared {
            thread_id: param_tid?.to_owned(),
        }),
        "thread/goal/updated" => {
            let goal = params.get("goal")?;
            if goal.is_null() {
                return Some(GoalEvent::Cleared {
                    thread_id: param_tid?.to_owned(),
                });
            }
            Some(GoalEvent::Updated(parse_goal_object(param_tid, goal)?))
        }
        _ => None,
    }
}

/// Extract a Goal mode result from a `thread/goal/get` or `thread/goal/set` JSON-RPC response
/// (`{ "goal": { ... } }` or `{ "goal": null }`). Returns `None` if the response does not contain
/// a valid goal field for `expected_thread`.
pub fn extract_goal_result(expected_thread: &str, result: &Value) -> Option<Option<GoalState>> {
    if expected_thread.is_empty() {
        return None;
    }
    let goal = result.get("goal")?;
    if goal.is_null() {
        return Some(None);
    }
    Some(Some(parse_goal_object(Some(expected_thread), goal)?))
}

fn say(text: &str) {
    eprintln!("entomatica-codex: {text}");
}

pub(crate) fn contains(line: &[u8], needle: &str) -> bool {
    line.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// Result of reading one bounded UTF-8 line without splitting frames.
pub(crate) enum LineRead {
    Line(String),
    TooLong,
    BadUtf8,
    Eof,
}

/// Read one `\n`-terminated line up to `limit` bytes. Retries `ErrorKind::Interrupted`, drains
/// over-long lines through `\n` before returning `TooLong` so framing never splits, and returns
/// `BadUtf8` for invalid UTF-8 without tearing down the stream.
pub(crate) fn read_line_bounded(from: &mut impl BufRead, limit: usize) -> LineRead {
    let mut line: Vec<u8> = Vec::new();
    let mut over = false;
    loop {
        let buffer = match from.fill_buf() {
            Ok(buffer) => buffer,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return LineRead::Eof,
        };
        if buffer.is_empty() {
            if over {
                return LineRead::TooLong;
            }
            if line.is_empty() {
                return LineRead::Eof;
            }
            return match String::from_utf8(line) {
                Ok(text) => LineRead::Line(text),
                Err(_) => LineRead::BadUtf8,
            };
        }
        let (take, end) = match buffer.iter().position(|b| *b == b'\n') {
            Some(at) => (at + 1, true),
            None => (buffer.len(), false),
        };
        if over {
            from.consume(take);
            if end {
                return LineRead::TooLong;
            }
        } else if line.len() + take > limit {
            over = true;
            line.clear();
            from.consume(take);
            if end {
                return LineRead::TooLong;
            }
        } else {
            line.extend_from_slice(&buffer[..take]);
            from.consume(take);
            if end {
                return match String::from_utf8(line) {
                    Ok(text) => LineRead::Line(text),
                    Err(_) => LineRead::BadUtf8,
                };
            }
        }
    }
}

/// Sleep briefly on transient `listener.incoming()` errors; return `false` to stop accepting on
/// fatal or repeated errors.
pub(crate) fn accept_backoff(err: &io::Error, errors: &mut u32, log: impl FnOnce(&str)) -> bool {
    let transient = matches!(
        err.kind(),
        io::ErrorKind::WouldBlock
            | io::ErrorKind::Interrupted
            | io::ErrorKind::ConnectionAborted
    );
    if !transient {
        log(&format!("stopped accepting owner connections: {err}"));
        return false;
    }
    *errors += 1;
    if *errors >= 20 {
        log(&format!(
            "stopped accepting owner connections after repeated errors: {err}"
        ));
        return false;
    }
    thread::sleep(Duration::from_millis(50));
    true
}

// Is this inside the folder of a copy of the Codex extension?
fn in_extension(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str().to_string_lossy().starts_with("openai.chatgpt-"))
}

// The real program: the one the file in Entomatica's own folder names, then the first `codex` on
// PATH that is not this program. Each choice that is not the file's is said on the error output.
// The extension puts its own program's folder last on the PATH of what it starts. When the file
// names a Codex extension's program, or one that has gone, that one runs: an update of the
// extension leaves the file naming the copy before.
fn real() -> std::result::Result<PathBuf, String> {
    let me = env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    let other = |path: &Path| {
        let runnable = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            }
            #[cfg(not(unix))]
            {
                path.is_file()
            }
        };
        runnable && path.canonicalize().ok() != me
    };
    let name = if cfg!(windows) { "codex.exe" } else { "codex" };
    let folders: Vec<PathBuf> = env::split_paths(&env::var_os("PATH").unwrap_or_default()).filter(|f| f.is_absolute()).collect();
    let own = folders.last().filter(|f| in_extension(f)).map(|f| f.join(name)).filter(|f| other(f));
    let file = home::dir().map(|dir| dir.join(NAMES));
    if let Ok(file) = &file {
        if let Ok(text) = fs::read_to_string(file) {
            let named = PathBuf::from(text.lines().next().unwrap_or_default().trim());
            let there = named.is_absolute() && other(&named);
            if let (Some(own), true) = (&own, !there || in_extension(&named)) {
                return Ok(own.clone());
            }
            if there {
                return Ok(named);
            }
            say(&format!(
                "{} does not name a Codex program this can start ({}), so codex is looked for on PATH",
                file.display(),
                named.display()
            ));
        }
    }
    for found in own.into_iter().chain(folders.iter().map(|f| f.join(name))) {
        if other(&found) {
            let where_ = file.as_ref().map_or_else(|_| NAMES.to_owned(), |f| f.display().to_string());
            say(&format!("{where_} names no Codex program, so the first codex on PATH runs: {}", found.display()));
            return Ok(found);
        }
    }
    let where_ = file.map_or_else(|_| NAMES.to_owned(), |f| f.display().to_string());
    Err(format!(
        "there is no Codex program to run. Write the full path of the Codex extension's own codex on the first line of {where_}, or put codex on PATH"
    ))
}

// Is this the server an editor starts, talking over its input and output? Its own tools and any
// other way of serving are passed straight through.
fn serving(args: &[OsString]) -> bool {
    let words: Vec<&str> = args.iter().map(|a| a.to_str().unwrap_or("")).collect();
    let Some(at) = words.iter().position(|w| *w == "app-server") else {
        return false;
    };
    let after = &words[at + 1..];
    let tools = ["daemon", "proxy", "generate-ts", "generate-json-schema", "help"];
    let other = ["--help", "-h", "--print-startup-config", "--startup-oauth"];
    if after.iter().any(|w| tools.contains(w) || other.contains(w)) {
        return false;
    }
    // Only the default way of serving, over input and output.
    let listen = after.iter().position(|w| *w == "--listen").and_then(|i| after.get(i + 1)).copied()
        .or_else(|| after.iter().find_map(|w| w.strip_prefix("--listen=")));
    listen.is_none_or(|l| l == "stdio://")
}

#[cfg(unix)]
fn pass(real: &Path, args: &[OsString]) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let error = Command::new(real).args(args).exec();
    say(&format!("could not start {}: {error}", real.display()));
    ExitCode::from(127)
}

#[cfg(not(unix))]
fn pass(real: &Path, args: &[OsString]) -> ExitCode {
    let mut command = Command::new(real);
    command.args(args);
    // Started by a process with no console, it would otherwise open a window of its own.
    if !program::has_console() {
        program::windowless(&mut command);
    }
    match command.spawn() {
        Ok(child) => {
            wrap::end_together(&child);
            wrap::code(wrap::wait(child))
        }
        Err(e) => {
            say(&format!("could not start {}: {e}", real.display()));
            ExitCode::from(127)
        }
    }
}

/// The program's entry.
pub fn codex() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let real = match real() {
        Ok(real) => real,
        Err(why) => {
            say(&why);
            return ExitCode::from(127);
        }
    };
    if serving(&args) {
        relay(&real, &args)
    } else {
        pass(&real, &args)
    }
}

// What the relay knows, shared by its threads.
#[derive(Default)]
struct State {
    /// The id of the extension's own `initialize`, once it has sent it.
    init: Option<Value>,
    /// Whether the server has answered it. Nothing of an owner's goes to the server before.
    ready: bool,
    clients: Vec<(u64, SyncSender<String>)>,
    next: u64,
    /// The ids of the owners' requests the server has not answered yet.
    asked: HashSet<String>,
    /// The threads the owners started that have had no message yet.
    unlisted: Vec<Unlisted>,
}

// A thread the server does not list yet, and the extension's title lookups that wait for it.
struct Unlisted {
    thread: String,
    lookups: Vec<Vec<u8>>,
}

impl State {
    // Keep a title lookup for a thread that is not listed yet. False when it is not one, and the
    // line is to go to the server now.
    fn keep(&mut self, message: &Value, line: &[u8]) -> bool {
        let Some(thread) = title_lookup(message) else { return false };
        let Some(unlisted) = self.unlisted.iter_mut().find(|u| u.thread == thread) else { return false };
        unlisted.lookups.push(line.to_vec());
        true
    }

    // The lookups to send now that a thread has its first message. It is not waited for again.
    fn listed(&mut self, message: &Value) -> Vec<Vec<u8>> {
        let params = &message["params"];
        if message["method"] != "item/completed" || params["item"]["type"] != "userMessage" {
            return Vec::new();
        }
        match self.unlisted.iter().position(|u| params["threadId"] == u.thread.as_str()) {
            Some(at) => self.unlisted.swap_remove(at).lookups,
            None => Vec::new(),
        }
    }
}

// The thread the extension wants a tab's title for: its host's own list request for one thread.
fn title_lookup(message: &Value) -> Option<&str> {
    if message["method"] != "thread/list" || !message["id"].as_str()?.starts_with(HOST_MARK) {
        return None;
    }
    match message["params"]["includedThreadIds"].as_array()?.as_slice() {
        [thread] => thread.as_str(),
        _ => None,
    }
}

type Shared = Arc<Mutex<State>>;
type ToServer = Arc<Mutex<Option<ChildStdin>>>;

// One line to every owner. One that has fallen too far behind, or gone, is let go.
fn tell(state: &mut State, message: &Value) {
    if state.clients.is_empty() {
        return;
    }
    let line = format!("{message}\n");
    state.clients.retain(|(_, to)| match to.try_send(line.clone()) {
        Ok(()) => true,
        Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => false,
    });
}

/// Server lifecycle notices that bypass the `LOOKED` cap so card state cannot hang on large
/// payloads.
const CRITICAL_NOTICES: [&str; 3] = [
    "\"turn/completed\"",
    "\"serverRequest/resolved\"",
    "\"thread/closed\"",
];

pub(crate) enum Piece<'a> {
    /// A whole line, with its newline when it had one.
    Whole(&'a [u8]),
    /// A piece of a line too long to hold, and whether it ends the line.
    Part(&'a [u8], bool),
}

// Read lines and hand each on. Stops when the input ends or `on` says to.
pub(crate) fn lines(from: &mut impl BufRead, mut on: impl FnMut(Piece) -> bool) {
    let mut line: Vec<u8> = Vec::new();
    let mut over = false;
    loop {
        let buffer = match from.fill_buf() {
            Ok(buffer) => buffer,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => &[][..],
        };
        if buffer.is_empty() {
            if over {
                on(Piece::Part(&line, true));
            } else if !line.is_empty() {
                on(Piece::Whole(&line));
            }
            return;
        }
        let (take, end) = match buffer.iter().position(|b| *b == b'\n') {
            Some(at) => (at + 1, true),
            None => (buffer.len(), false),
        };
        let piece = &buffer[..take];
        let go = if over {
            over = !end;
            on(Piece::Part(piece, end))
        } else if line.len() + take > LONGEST {
            over = !end;
            let held = std::mem::take(&mut line);
            (held.is_empty() || on(Piece::Part(&held, false))) && on(Piece::Part(piece, end))
        } else {
            line.extend_from_slice(piece);
            if end {
                let go = on(Piece::Whole(&line));
                line.clear();
                go
            } else {
                true
            }
        };
        from.consume(take);
        if !go {
            return;
        }
    }
}

pub(crate) fn parsed(line: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(line.trim_ascii_end()).ok().filter(Value::is_object)
}

// One whole line to the server, in one write. False when it has gone.
fn send_line(to: &ToServer, line: &[u8]) -> bool {
    match to.lock() {
        Ok(mut server) => server.as_mut().is_some_and(|s| s.write_all(line).and_then(|()| s.flush()).is_ok()),
        Err(_) => false,
    }
}

// The extension's lines, to the server. Each whole line goes in one write, so that an owner's
// request never lands inside one. The extension's `initialize` is noted, and each of its requests
// that names a thread is told to the owners, after it has gone to the server. A title lookup for a
// thread the server does not list yet is kept for `from_server` to send.
fn from_extension(shared: Shared, to: ToServer) {
    let mut input = BufReader::with_capacity(1 << 16, io::stdin().lock());
    let mut held: Option<std::sync::MutexGuard<'_, Option<ChildStdin>>> = None;
    lines(&mut input, |piece| match piece {
        Piece::Whole(line) => {
            let ready = shared.lock().map(|s| s.ready).unwrap_or(true);
            let named = contains(line, "\"threadId\"") || contains(line, "\"conversationId\"");
            let initial = !ready && contains(line, "\"initialize\"");
            let message = (named || initial).then(|| parsed(line)).flatten();
            if let (true, Some(message)) = (initial, &message) {
                if message["method"] == "initialize" && message.get("id").is_some() {
                    if let Ok(mut state) = shared.lock() {
                        state.init = Some(message["id"].clone());
                    }
                }
            }
            if contains(line, "\"includedThreadIds\"") {
                if let (Some(message), Ok(mut state)) = (parsed(line), shared.lock()) {
                    if state.keep(&message, line) {
                        return true;
                    }
                }
            }
            let sent = send_line(&to, line);
            if let (true, Some(message)) = (named, &message) {
                let method = message["method"].as_str();
                let params = &message["params"];
                let thread = params["threadId"].as_str().or_else(|| params["conversationId"].as_str());
                if let (Some(method), Some(thread), true) = (
                    method,
                    thread,
                    message.get("id").is_some_and(|v| !v.is_null()),
                ) {
                    if let Ok(mut state) = shared.lock() {
                        tell(&mut state, &json!({ "extension": { "method": method, "thread": thread } }));
                    }
                }
            }
            sent
        }
        Piece::Part(part, end) => {
            if held.is_none() {
                match to.lock() {
                    Ok(guard) => held = Some(guard),
                    Err(_) => return false,
                }
            }
            let sent = held
                .as_mut()
                .and_then(|guard| guard.as_mut())
                .is_some_and(|s| s.write_all(part).and_then(|()| s.flush()).is_ok());
            if end {
                held = None;
            }
            sent
        }
    });
    drop(held);
    // The extension has closed the conversation: the server is told by its input closing.
    if let Ok(mut server) = to.lock() {
        server.take();
    }
}

// The server's lines, to the extension, all but the answers to the owners' own requests. Those,
// and the notices an owner follows, go to the owners as well. The answer to the extension's own
// `initialize` makes the server ready for the owners, once the extension has it. The first message
// of a thread an owner started sends the title lookups that waited for it.
fn from_server(shared: Shared, to: ToServer, from: impl Read) {
    let mut input = BufReader::with_capacity(1 << 16, from);
    let mut out = io::stdout().lock();
    let mut write = |bytes: &[u8]| out.write_all(bytes).and_then(|()| out.flush()).is_ok();
    lines(&mut input, |piece| match piece {
        Piece::Whole(line) => {
            let (ready, owners, init, unlisted) = match shared.lock() {
                Ok(state) => (state.ready, !state.clients.is_empty(), state.init.is_some(), !state.unlisted.is_empty()),
                Err(_) => (true, false, false, false),
            };
            let ours = contains(line, MARK_QUOTED);
            let critical = owners && CRITICAL_NOTICES.iter().any(|n| contains(line, n));
            let matched_notice = owners && NOTICES.iter().any(|n| contains(line, n));
            if matched_notice && !critical && line.len() > LOOKED {
                say(&format!(
                    "skipped oversized server notice ({} bytes)",
                    line.len()
                ));
            }
            let wanted = critical || (matched_notice && line.len() <= LOOKED);
            let answer = !ready && init && contains(line, "\"result\"");
            let first = unlisted && contains(line, "\"item/completed\"") && contains(line, "\"userMessage\"");
            let Some(message) = (ours || wanted || answer || first).then(|| parsed(line)).flatten() else {
                return write(line);
            };
            let response = message.get("method").is_none();
            let owned = ours && response && shared.lock().is_ok_and(|mut s| message["id"].as_str().is_some_and(|id| s.asked.remove(id)));
            if owned {
                if let Ok(mut state) = shared.lock() {
                    // Only the answer to `thread/start` carries a thread.
                    if let Some(thread) = message["result"]["thread"]["id"].as_str() {
                        state.unlisted.push(Unlisted { thread: thread.to_owned(), lookups: Vec::new() });
                    }
                    tell(&mut state, &json!({ "server": message }));
                }
                return true;
            }
            let went = write(line);
            if let Ok(mut state) = shared.lock() {
                if wanted {
                    tell(&mut state, &json!({ "server": message }));
                }
                if answer && response && message.get("result").is_some() && state.init.as_ref() == message.get("id") {
                    state.ready = true;
                    tell(&mut state, &json!({ "relay": { "ready": true } }));
                }
                let lookups = if first { state.listed(&message) } else { Vec::new() };
                if !lookups.is_empty() {
                    // Not from here: the server may be waiting for this thread to read.
                    let to = to.clone();
                    thread::spawn(move || lookups.iter().all(|line| send_line(&to, line)));
                }
            }
            went
        }
        Piece::Part(part, _) => write(part),
    });
}

// One owner on the endpoint. Its first line is the token; nothing is sent to it before. Then it
// may only ask: each line must be one of the requests it may make, with an id of its own.
fn owner(stream: Stream, token: &str, shared: Shared, to: ToServer) {
    let mut link = wire::Link::new(stream);
    match read_line_bounded(&mut link.recv, 256) {
        LineRead::Line(first) if first.trim_end() == token => {}
        _ => return,
    }
    let (send, queue) = mpsc::sync_channel::<String>(BEHIND);
    let me = {
        let Ok(mut state) = shared.lock() else { return };
        state.next += 1;
        let me = state.next;
        let _ = send.try_send(format!("{}\n", json!({ "relay": { "ready": state.ready } })));
        state.clients.push((me, send.clone()));
        me
    };
    let mut out = link.send.clone();
    thread::spawn(move || {
        for line in queue {
            if out.write_all(line.as_bytes()).and_then(|()| out.flush()).is_err() {
                break;
            }
        }
    });
    let refuse = |id: &Value, why: &str| {
        let _ = send.try_send(format!("{}\n", json!({ "refused": { "id": id, "why": why } })));
    };
    loop {
        let line = match read_line_bounded(&mut link.recv, OWNER_LINE as usize) {
            LineRead::Eof => break,
            LineRead::TooLong => {
                refuse(&Value::Null, "A line is longer than the relay accepts");
                continue;
            }
            LineRead::BadUtf8 => {
                refuse(&Value::Null, "A line is not valid UTF-8");
                continue;
            }
            LineRead::Line(line) => line,
        };
        if line.trim().is_empty() {
            continue;
        }
        let Some(mut message) = parsed(line.as_bytes()) else {
            refuse(&Value::Null, "A line that is not a JSON object");
            continue;
        };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message["method"].as_str();
        let asks = method.is_some_and(|m| ASKS.contains(&m));
        let marked = id.as_str().is_some_and(|i| i.starts_with(MARK) && i.len() <= 100);
        if !asks || !marked || message.get("result").is_some() || message.get("error").is_some() {
            refuse(&id, "Only thread/start, thread/name/set, turn/start, turn/interrupt, thread/goal/get and thread/goal/set may be asked, each with an id that begins ento-");
            continue;
        }
        if method == Some("thread/goal/set") && has_budget_override(&message["params"]) {
            refuse(&id, "Goal budget overrides are not permitted through the relay");
            continue;
        }
        if !shared.lock().map(|s| s.ready).unwrap_or(false) {
            refuse(&id, "The extension's own initialize has not been answered yet");
            continue;
        }
        if let (Some(id), Ok(mut state)) = (id.as_str(), shared.lock()) {
            state.asked.insert(id.to_owned());
        }
        message["jsonrpc"] = json!("2.0");
        let text = format!("{message}\n");
        let sent = match to.lock() {
            Ok(mut server) => server.as_mut().is_some_and(|s| s.write_all(text.as_bytes()).and_then(|()| s.flush()).is_ok()),
            Err(_) => false,
        };
        if !sent {
            refuse(&id, "The server has gone");
        }
    }
    if let Ok(mut state) = shared.lock() {
        state.clients.retain(|(n, _)| *n != me);
    }
}

/// Where a window's relay says where it serves: `<home>/codex-relay/<window>.json`.
pub fn announced(window: u32) -> Result<PathBuf> {
    Ok(home::folder(FOLDER)?.join(format!("{window}.json")))
}

// What a relay writes there.
struct Served {
    file: PathBuf,
    token: String,
    #[cfg(unix)]
    socket: PathBuf,
}

impl Served {
    // Remove what this relay announced, and only that: a server the window started after this
    // one may already have put its own in its place.
    fn clean(&self) {
        if fs::read_to_string(&self.file).is_ok_and(|text| {
            serde_json::from_str::<Value>(&text).is_ok_and(|v| v["token"] == self.token)
        }) {
            let _ = fs::remove_file(&self.file);
        }
        #[cfg(unix)]
        let _ = fs::remove_file(&self.socket);
    }
}

// The window this serves, its editor's extension host: the program that started this one, or the one
// that started the original app's relay when that runs this. On Windows that relay is a program
// that starts node, and node starts this.
fn window() -> Option<u32> {
    let above = program::above(3);
    let theirs = above.iter().take(2).position(|(_, runs)| runs.contains(THEIRS));
    above.get(theirs.map_or(0, |at| at + 1)).map(|(process, _)| *process)
}

// Open the endpoint for this window's owners and say where it is.
fn serve(shared: &Shared, to: &ToServer) -> Result<Served> {
    let window = window().context("the window that started this program cannot be found")?;
    let file = announced(window)?;
    let token = wire::secret()?;
    let tag = wire::secret()?;
    #[cfg(windows)]
    let (name, listener) = {
        let name = format!("entomatica-codex-{tag}");
        let listener = ListenerOptions::new()
            .name(name.as_str().to_ns_name::<GenericNamespaced>()?)
            .create_sync()
            .context("could not open the board's pipe")?;
        (name, listener)
    };
    #[cfg(unix)]
    let (name, listener, socket) = {
        let socket = file.with_file_name(format!("{}.sock", &tag[..16]));
        let name = socket.to_string_lossy().into_owned();
        let listener = ListenerOptions::new()
            .name(socket.as_path().to_fs_name::<GenericFilePath>()?)
            .create_sync()
            .context("could not open the board's socket")?;
        (name, listener, socket)
    };
    let record = json!({
        "relay": std::process::id(),
        "window": window,
        "name": name,
        "token": token,
    });
    let staged = file.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&staged, record.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&staged, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&staged, &file).inspect_err(|_| {
        let _ = fs::remove_file(&staged);
        #[cfg(unix)]
        let _ = fs::remove_file(&socket);
    })?;
    let (shared, to, kept) = (shared.clone(), to.clone(), token.clone());
    thread::spawn(move || {
        let mut errors = 0u32;
        for stream in listener.incoming() {
            let stream = match stream {
                Ok(stream) => {
                    errors = 0;
                    stream
                }
                Err(err) => {
                    if !accept_backoff(&err, &mut errors, say) {
                        break;
                    }
                    continue;
                }
            };
            let (shared, to, token) = (shared.clone(), to.clone(), kept.clone());
            thread::spawn(move || owner(stream, &token, shared, to));
        }
    });
    Ok(Served {
        file,
        token,
        #[cfg(unix)]
        socket,
    })
}

fn relay(real: &Path, args: &[OsString]) -> ExitCode {
    let mut command = Command::new(real);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    // Started by a process with no console: the server must not open a window.
    program::windowless(&mut command);
    wrap::end_with_me(&mut command);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            say(&format!("could not start {}: {e}", real.display()));
            return ExitCode::from(127);
        }
    };
    wrap::end_together(&child);
    let to: ToServer = Arc::new(Mutex::new(child.stdin.take()));
    let Some(from) = child.stdout.take() else {
        return wrap::code(wrap::wait(child));
    };
    let shared: Shared = Arc::default();
    // The relay's own part. If it fails, the extension's traffic still passes.
    let served = match serve(&shared, &to) {
        Ok(served) => Some(served),
        Err(error) => {
            say(&format!("the board cannot reach Codex's panel in this window: {error:#}"));
            None
        }
    };
    {
        let (shared, to) = (shared.clone(), to.clone());
        thread::spawn(move || from_extension(shared, to));
    }
    let (done, passed) = mpsc::channel();
    {
        let (shared, to) = (shared.clone(), to.clone());
        thread::spawn(move || {
            from_server(shared, to, from);
            let _ = done.send(());
        });
    }
    let status = wrap::wait(child);
    if let Some(served) = &served {
        served.clean();
    }
    // What the server said last reaches the extension, unless something it started still holds
    // its output open.
    let _ = passed.recv_timeout(Duration::from_secs(3));
    wrap::code(status)
}

/// Connect to the relay that serves this window, and prove that this is the same user. None when
/// no relay serves it, with why.
pub fn connect(window: u32) -> Result<wire::Link> {
    let file = announced(window)?;
    let text = fs::read_to_string(&file).with_context(|| format!("no relay has said that it serves window {window} ({} is missing)", file.display()))?;
    let told: Value = serde_json::from_str(&text).context("the relay's note is damaged")?;
    let (Some(name), Some(token)) = (told["name"].as_str(), told["token"].as_str()) else {
        bail!("the relay's note is damaged");
    };
    ensure!(told["window"].as_u64() == Some(u64::from(window)), "the relay's note names another window");
    #[cfg(windows)]
    let stream = Stream::connect(name.to_ns_name::<GenericNamespaced>()?);
    #[cfg(unix)]
    let stream = Stream::connect(Path::new(name).to_fs_name::<GenericFilePath>()?);
    let stream = stream.context("the relay that said it serves this window has gone")?;
    let mut link = wire::Link::new(stream);
    link.send.write_all(format!("{token}\n").as_bytes())?;
    link.send.flush()?;
    Ok(link)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn budget_override_guard_checks_nested_and_case_insensitive_keys() {
        assert!(!has_budget_override(&json!({
            "threadId": "t",
            "status": "active",
            "objective": "keep budget under control"
        })));
        assert!(has_budget_override(&json!({ "threadId": "t", "tokenBudget": 100 })));
        assert!(has_budget_override(&json!({ "threadId": "t", "goal": { "tokenBudget": 100 } })));
        assert!(has_budget_override(&json!({ "threadId": "t", "goal": { "TOKEN_BUDGET": 100 } })));
        assert!(has_budget_override(&json!({ "threadId": "t", "goal": { "maxTokens": 100 } })));
        assert!(has_budget_override(&json!({ "threadId": "t", "budget": { "tokens": 100 } })));
        assert!(has_budget_override(&json!({ "threadId": "t", "goal": { "budget": { "limit": 100 } } })));
        assert!(has_budget_override(&json!({ "threadId": "t", "goals": [{ "time_budget": 10 }] })));
    }

    #[test]
    fn read_line_bounded_drains_long_and_skips_bad_utf8_without_splitting() {
        let mut data = Vec::new();
        data.extend_from_slice(b"1234567890abcdef\n");
        data.extend_from_slice(&[0xff, 0xfe, b'\n']);
        data.extend_from_slice(b"ok\n");
        let mut reader = BufReader::with_capacity(4, Cursor::new(data));
        assert!(matches!(read_line_bounded(&mut reader, 8), LineRead::TooLong));
        assert!(matches!(read_line_bounded(&mut reader, 8), LineRead::BadUtf8));
        assert!(matches!(read_line_bounded(&mut reader, 8), LineRead::Line(s) if s == "ok\n"));
        assert!(matches!(read_line_bounded(&mut reader, 8), LineRead::Eof));
    }
}
