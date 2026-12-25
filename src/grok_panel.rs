//! `entomatica-grok`: the program the Grok extension (`pawelhuryn.grok-vscode-phuryn`) runs in
//! place of `grok` when its `grok.cliPath` setting names it. The extension starts it for panel
//! conversations as `<program> agent ... stdio` and talks newline-delimited ACP JSON-RPC to it.
//! This starts the real `grok` with the same words and passes every line both ways, unchanged and
//! whole. Beside that it serves the window's board owners on a local endpoint only this user can
//! use, announced by window PID under `<ENTOMATICA_HOME>/grok-relay/<window>.json`: owners may add
//! their own allowed requests (`session/new`, `session/load`, `session/prompt` marked with
//! `ento-`, and the `session/cancel` notice), and answers to those are held back from the
//! extension. Any other start (`--version`, `login`, `agent --help`, and the like) runs the real
//! `grok` and nothing more.
//!
//! Safety invariants mirroring `entomatica-codex` (`src/relay.rs`):
//! - Passes every extension <-> Grok line transparently and unchanged (holding back only replies
//!   whose string `id` starts with `ento-`). The only lines it adds or changes, all on purpose:
//!   an owner's `session/prompt` is shown in the panel first as a quoted line
//!   (`> From the Entomatica board:`), since the extension draws no bubble for it; an owner's
//!   `resume` op turns the extension's next `session/new` (within 60 s) into a `session/load` of
//!   that session, answered to the extension under the loaded id, with the session's replayed
//!   prompts quoted the same way while it loads; and an owner's Stop goes as `session/cancel`.
//! - NEVER answers approvals, permissions, user-input prompts, plans, or elicitations — those are
//!   exclusively the user's in the panel; any owner message with `result`/`error`, an unmarked
//!   `id`, or a method outside `ASKS` is refused.
//! - NEVER reads or writes VS Code settings from Rust (opt-in Connect/Disconnect with modal
//!   confirmation and prior-value restore belongs strictly in the editor extension).
//! - NEVER spawns visible console windows on Windows (`CREATE_NO_WINDOW`).
//! - Stores files strictly under Entomatica's own home (`ENTOMATICA_HOME`, default `~/.entomatica`),
//!   never `~/.entomatical`.
//!
//! Adapted in behaviour from `wrapper/entomatical-grok.js`,
//! `wrapper/relay-core.js`, and `src/providerPanel.ts`
//! from `r-spring/entomatical` `development/entomatica` at
//! `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee` (GNU GPL version 3, by its LICENSE file). Changed
//! from there: the code is new Rust mirroring `src/relay.rs`; endpoints are announced per window
//! PID with a 128-bit per-user token over a Windows named pipe or private Unix socket; a resume is
//! armed by an owner over that endpoint instead of a `pending.json` any process in the folder
//! could take; no VS Code setting is read or written in Rust (the real `grok` is the one named in
//! `grok-program`, else the value Connect kept in `grok-panel-before.json`, else `grok` on PATH);
//! and owners are held to a strict request-only allowlist.

use crate::board::{Board, Claim, Step, Task};
use crate::hooks::{self, Told};
use crate::session::{checkout, plain};
use crate::{home, program, relay as codex_relay, wire, wrap};
pub use crate::wire::{Link, Pipe};
use anyhow::{bail, ensure, Context, Result};
use interprocess::local_socket::{prelude::*, ListenerOptions, Stream};
#[cfg(unix)]
use interprocess::local_socket::GenericFilePath;
#[cfg(windows)]
use interprocess::local_socket::GenericNamespaced;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, ExitCode, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The file in Entomatica's own folder whose first line is the full path of the real `grok`.
pub const NAMES: &str = "grok-program";
/// The file in Entomatica's own folder where the editor's Connect kept what `grok.cliPath` named
/// before (`{"value": <path or null>}`). Only read here, as a place to find the real `grok`.
pub const BEFORE: &str = "grok-panel-before.json";
/// The id of the relay's own `session/load` for a resume. Owners' ids may not begin with
/// [`RESERVED`].
const RESUME_ID: &str = "ento-relay-load";
/// How the relay's own request ids begin; refused in an owner's line.
const RESERVED: &str = "ento-relay-";
/// How long an armed resume waits for the extension's next `session/new`.
const RESUME_WINDOW: Duration = Duration::from_secs(60);
/// How long a held `session/new` waits for Grok to answer the relay's `session/load`.
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// The folder in Entomatica's own folder where each relay announces where it serves its window.
pub const FOLDER: &str = "grok-relay";
/// How the ids of the owners' own requests begin.
pub const MARK: &str = "ento-";
/// Pre-quoted prefix for scanning JSON lines without per-line allocation.
const MARK_QUOTED: &str = "\"ento-";
/// The VS Code Grok extension id.
pub const EXTENSION: &str = "pawelhuryn.grok-vscode-phuryn";
/// The VS Code setting section and key for the Grok CLI path (mutated ONLY by extension opt-in).
pub const SETTING_SECTION: &str = "grok";
pub const SETTING_KEY: &str = "cliPath";
/// Where a Grok panel task runs, for `show ID`.
pub const RUNS_IN: &str =
    "Grok's own panel, in the editor window whose Grok runs through entomatica-grok";
/// What `show ID` says of a Grok panel task's permission mode.
pub const MODE: &str = "Grok's panel runs with its own permissions and approvals. Approvals and questions are answered by you in the panel";
/// What an owner may ask of the Grok ACP server. Nothing else, and never an answer. All but
/// `session/cancel` (an ACP notice, sent without an id) carry an id that begins `ento-`.
pub const ASKS: [&str; 4] = [
    "session/new",
    "session/load",
    "session/prompt",
    "session/cancel",
];

/// The longest server line inspected for owner notices.
const LOOKED: usize = 4 << 20;
/// The longest line an owner may send.
const OWNER_LINE: usize = 16 << 20;
/// How many lines a slow owner may fall behind before being dropped. Extension traffic never waits.
const BEHIND: usize = 4096;
/// Upper bound on tracked in-flight request maps so long sessions stay bounded.
const TRACKED_CAP: usize = 256;
/// Upper bound on remembered session ids per relay process.
const SESSIONS_CAP: usize = 64;

/// Server messages forwarded to connected owners besides answers to their own `ento-` requests
/// and tracked `session/new` / `session/prompt` replies. Matched as bytes before parsing JSON.
const NOTICES: [&str; 12] = [
    "\"session/update\"",
    "\"session/request_permission\"",
    "\"elicitation/create\"",
    "ask_user_question",
    "exit_plan_mode",
    "ask_user",
    "ask_question",
    "exit_plan",
    "request_permission",
    "user_input",
    "request_approval",
    "\"stopReason\"",
];

/// Announcement written to `<ENTOMATICA_HOME>/grok-relay/<window>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayAnnouncement {
    pub relay: u32,
    pub window: u32,
    pub name: String,
    pub token: String,
}

fn say(text: &str) {
    eprintln!("entomatica-grok: {text}");
}

/// Whether a Grok ACP server-initiated method requires the human user's answer in the panel
/// (approval, permission, user question, plan approval, elicitation). The relay NEVER answers
/// any of these.
pub fn is_user_wait_method(method: &str) -> bool {
    const EXACT: [&str; 6] = [
        "session/request_permission",
        "elicitation/create",
        "x.ai/ask_user_question",
        "_x.ai/ask_user_question",
        "x.ai/exit_plan_mode",
        "_x.ai/exit_plan_mode",
    ];
    const PARTS: [&str; 6] = [
        "ask_user",
        "ask_question",
        "exit_plan",
        "request_permission",
        "user_input",
        "request_approval",
    ];
    EXACT.iter().any(|m| method.eq_ignore_ascii_case(m))
        || PARTS.iter().any(|needle| codex_relay::contains_ascii_ci(method, needle))
}

/// Whether a session identifier is safe to store or pass as a session key.
pub fn safe_session_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 100 {
        return false;
    }
    if id == "pending" || id.starts_with("taken-") || id.starts_with("failed-") {
        return false;
    }
    bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'_' | b'-'))
}

/// Format a prompt as quoted Markdown lines (`> ...`) for panel display. Lines end at `\n` or
/// `\r\n`, as in the original relay.
pub fn quote_prompt(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            out.push('\n');
        }
        out.push_str("> ");
        out.push_str(line.strip_suffix('\r').unwrap_or(line));
    }
    out
}

/// The line the panel shows for a board prompt: an agent message chunk, since the extension
/// draws no bubble for a user chunk it did not send itself.
pub fn board_prompt_chunk(session: &str, text: &str) -> Value {
    chunk(session, format!("\n\n> From the Entomatica board:\n{}\n\n", quote_prompt(text)))
}

fn chunk(session: &str, text: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session,
            "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } },
        },
    })
}

/// While a resumed session loads, Grok replays its prompts as `user_message_chunk`, which the
/// extension draws only for its own `session/load`: such a line for `expected_session` is returned
/// quoted as an agent chunk instead. Any other session/message, or a chunk marked
/// `hideFromScrollback`, gives `None`.
pub fn quoted_replay(message: &Value, expected_session: &str) -> Option<Value> {
    if message["method"] != "session/update" {
        return None;
    }
    let params = &message["params"];
    if params["sessionId"].as_str() != Some(expected_session) {
        return None;
    }
    let update = &params["update"];
    if update["sessionUpdate"] != "user_message_chunk" || update["_meta"]["hideFromScrollback"] == true {
        return None;
    }
    let text = update["content"]["text"].as_str()?;
    Some(chunk(expected_session, format!("\n\n{}\n\n", quote_prompt(text))))
}

/// The text a board prompt shows in the panel: the owner's `quote` when it gives one (the person's
/// words without the brief), else the prompt's text blocks.
pub fn prompt_shown(message: &Value) -> String {
    if let Some(quote) = message["quote"].as_str() {
        return quote.to_owned();
    }
    let mut shown = String::new();
    for block in message["params"]["prompt"].as_array().into_iter().flatten() {
        if let Some(text) = block["text"].as_str() {
            if !shown.is_empty() {
                shown.push('\n');
            }
            shown.push_str(text);
        }
    }
    shown
}

/// Validate a JSON-RPC message an owner wants to send through the Grok relay. Enforces the exact
/// safety invariants of `entomatica-codex`:
/// - Must be a JSON object
/// - Must NOT carry `result` or `error` (owners may NEVER answer approvals or server requests)
/// - `method` must be in `ASKS` (`session/new`, `session/load`, `session/prompt`, `session/cancel`)
/// - `id` must be a string beginning with `ento-` (not `ento-relay-`) of length at most 100;
///   only `session/cancel`, an ACP notice, may go without one
/// - `session/prompt` must name a safe `sessionId`, since the panel is shown it first
/// - Extension's `initialize` must already have been answered (`ready == true`)
pub fn validate_owner_request(message: &Value, ready: bool) -> std::result::Result<(), &'static str> {
    if !message.is_object() {
        return Err("A line that is not a JSON object");
    }
    let method = message["method"].as_str().filter(|m| ASKS.contains(m));
    let id = message.get("id").filter(|v| !v.is_null());
    let marked = id
        .and_then(Value::as_str)
        .is_some_and(|i| i.starts_with(MARK) && !i.starts_with(RESERVED) && i.len() <= 100);
    let notice = method == Some("session/cancel") && id.is_none();
    if method.is_none() || !(marked || notice) || message.get("result").is_some() || message.get("error").is_some() {
        return Err("Only session/new, session/load and session/prompt, each with an id that begins ento-, and the session/cancel notice may be asked");
    }
    if method == Some("session/prompt")
        && !message["params"]["sessionId"].as_str().is_some_and(safe_session_id)
    {
        return Err("A session/prompt must name the session it goes to");
    }
    if !ready {
        return Err("The extension's own initialize has not been answered yet");
    }
    Ok(())
}

/// Validate an owner's `{"op": "resume", "sessionId", "cwd"?}` line, giving the session and the
/// folder it loads in (a full path, or `None` for the extension's own).
pub fn resume_op(message: &Value) -> std::result::Result<(String, Option<String>), &'static str> {
    let session = message["sessionId"]
        .as_str()
        .filter(|s| safe_session_id(s))
        .ok_or("A resume must name a session id of letters, digits, dot, dash and underscore")?;
    let cwd = match message.get("cwd") {
        None | Some(Value::Null) => None,
        Some(Value::String(c)) if Path::new(c).is_absolute() => Some(c.clone()),
        Some(_) => return Err("A resume's cwd must be a full path"),
    };
    Ok((session.to_owned(), cwd))
}

/// Whether this invocation is the Grok extension's ACP stdio server (`grok agent ... stdio`), as
/// opposed to `--version`, `login`, `agent --help`, or any other direct command.
pub fn serving(args: &[OsString]) -> bool {
    let words: Vec<&str> = args.iter().map(|a| a.to_str().unwrap_or("")).collect();
    if words.first().copied() != Some("agent") {
        return false;
    }
    let after = &words[1..];
    if after
        .iter()
        .any(|w| matches!(*w, "--help" | "-h" | "help"))
    {
        return false;
    }
    after.contains(&"stdio")
}

// Find the real `grok` executable: first the path on the first line of `<home>/grok-program`,
// then the first runnable `grok` on PATH (absolute entries only), then `~/.grok/bin/grok`, never
// matching this binary itself.
fn real() -> std::result::Result<PathBuf, String> {
    let me = env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    let other = |path: &Path| {
        let runnable = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                path.metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            }
            #[cfg(not(unix))]
            {
                path.is_file()
            }
        };
        runnable && path.canonicalize().ok() != me
    };
    let file = home::dir().map(|dir| dir.join(NAMES));
    if let Ok(file) = &file {
        if let Ok(text) = fs::read_to_string(file) {
            let named = PathBuf::from(text.lines().next().unwrap_or_default().trim());
            if named.is_absolute() && other(&named) {
                return Ok(named);
            }
            say(&format!(
                "{} does not name a Grok program this can start ({}), so grok is looked for on PATH",
                file.display(),
                named.display()
            ));
        }
    }
    let name = if cfg!(windows) { "grok.exe" } else { "grok" };
    // What `grok.cliPath` named before Connect, when that is a real grok and not a relay.
    let kept = home::dir()
        .ok()
        .and_then(|dir| fs::read_to_string(dir.join(BEFORE)).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|v| v["value"].as_str().map(|s| PathBuf::from(s.trim())));
    if let Some(kept) = kept {
        let relay = kept
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().starts_with("entomatica"));
        if kept.is_absolute() && !relay && other(&kept) {
            return Ok(kept);
        }
    }
    for folder in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        if !folder.is_absolute() {
            continue;
        }
        let found = folder.join(name);
        if other(&found) {
            let where_ = file
                .as_ref()
                .map_or_else(|_| NAMES.to_owned(), |f| f.display().to_string());
            say(&format!(
                "{where_} names no Grok program, so the first grok on PATH runs: {}",
                found.display()
            ));
            return Ok(found);
        }
    }
    if let Ok(user) = home::user() {
        let known = user.join(".grok").join("bin").join(name);
        if other(&known) {
            let where_ = file
                .as_ref()
                .map_or_else(|_| NAMES.to_owned(), |f| f.display().to_string());
            say(&format!(
                "{where_} names no Grok program, so {} runs",
                known.display()
            ));
            return Ok(known);
        }
    }
    let where_ = file.map_or_else(|_| NAMES.to_owned(), |f| f.display().to_string());
    Err(format!(
        "there is no Grok program to run. Write the full path of grok on the first line of {where_}, or put grok on PATH"
    ))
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

/// Entry point for the `entomatica-grok` relay binary.
pub fn grok() -> ExitCode {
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

#[derive(Default)]
struct State {
    /// The id of the extension's own `initialize`, once sent.
    init: Option<Value>,
    /// Whether the server has answered `initialize`. No owner request is sent before this.
    ready: bool,
    clients: Vec<(u64, SyncSender<String>)>,
    next: u64,
    /// Open extension-initiated `session/new` request ids.
    new_ids: HashSet<String>,
    /// Open extension-initiated `session/prompt` request ids -> sessionId.
    ext_prompts: HashMap<String, String>,
    /// Open server-initiated user-wait requests (approvals/questions) -> sessionId.
    pending_user_requests: HashMap<String, String>,
    /// Known session ids seen on this connection.
    sessions: Vec<String>,
    /// A resume an owner armed: the session, the folder it loads in, and when it was armed.
    resume: Option<(String, Option<String>, Instant)>,
    /// The extension's `session/new` held while the armed session loads, that session, and when
    /// the load started.
    held: Option<(Value, String, Instant)>,
}

type Shared = Arc<Mutex<State>>;
type ToServer = Arc<Mutex<Option<ChildStdin>>>;
/// The extension's side. Locked per whole line, so a line the relay adds never splits another.
type ToExtension = Arc<Mutex<io::Stdout>>;

fn put(to: &ToExtension, bytes: &[u8]) -> bool {
    match to.lock() {
        Ok(mut out) => out.write_all(bytes).and_then(|()| out.flush()).is_ok(),
        Err(_) => false,
    }
}

// Clear a stuck `session/load` once it passes `LOAD_TIMEOUT`, replying an error to the extension.
fn expire_held(shared: &Shared, ext: &ToExtension) {
    let reply = {
        let Ok(mut state) = shared.lock() else {
            return;
        };
        if !state
            .held
            .as_ref()
            .is_some_and(|(_, _, at)| at.elapsed() >= LOAD_TIMEOUT)
        {
            return;
        }
        let Some((id, session, _)) = state.held.take() else {
            return;
        };
        let error = json!({
            "code": -32000,
            "message": "Timed out waiting for Grok to load the resumed session",
        });
        tell(
            &mut state,
            &json!({ "resume": { "failed": session, "error": error } }),
        );
        json!({ "jsonrpc": "2.0", "id": id, "error": error })
    };
    put(ext, format!("{reply}\n").as_bytes());
}

// The relay's own `session/load` in place of the extension's `session/new` `id`, when an owner
// armed a resume less than a minute ago and none is loading.
fn take_resume(shared: &Shared, ext: &ToExtension, id: &Value, params: &Value) -> Option<Value> {
    expire_held(shared, ext);
    let mut state = shared.lock().ok()?;
    if state.held.is_some() {
        return None;
    }
    let (session, cwd, at) = state.resume.take()?;
    if at.elapsed() > RESUME_WINDOW {
        return None;
    }
    let cwd = cwd.map_or_else(|| params["cwd"].clone(), Value::String);
    let servers = params.get("mcpServers").cloned().unwrap_or_else(|| json!([]));
    let load = json!({
        "jsonrpc": "2.0",
        "id": RESUME_ID,
        "method": "session/load",
        "params": { "sessionId": session, "cwd": cwd, "mcpServers": servers },
    });
    state.held = Some((id.clone(), session, Instant::now()));
    drop(state);
    let (shared, ext) = (shared.clone(), ext.clone());
    thread::spawn(move || {
        thread::sleep(LOAD_TIMEOUT);
        expire_held(&shared, &ext);
    });
    Some(load)
}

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

fn remember_session(state: &mut State, sid: &str) {
    if !safe_session_id(sid) || state.sessions.iter().any(|s| s == sid) {
        return;
    }
    if state.sessions.len() >= SESSIONS_CAP {
        state.sessions.remove(0);
    }
    state.sessions.push(sid.to_owned());
}

fn insert_bounded(map: &mut HashMap<String, String>, key: String, val: String) {
    if map.len() >= TRACKED_CAP && !map.contains_key(&key) {
        if let Some(first) = map.keys().next().cloned() {
            map.remove(&first);
        }
    }
    map.insert(key, val);
}

fn matches_tracked_id(shared: &Shared, line: &[u8]) -> bool {
    let Ok(state) = shared.lock() else {
        return false;
    };
    state
        .new_ids
        .iter()
        .chain(state.ext_prompts.keys())
        .any(|key| codex_relay::contains(line, key))
}

// Extension -> Grok lines. Every byte is forwarded transparently and unchanged.
fn from_extension(shared: Shared, to: ToServer, ext: ToExtension) {
    let mut input = BufReader::with_capacity(1 << 16, io::stdin().lock());
    let mut held: Option<std::sync::MutexGuard<'_, Option<ChildStdin>>> = None;
    codex_relay::lines(&mut input, |piece| match piece {
        codex_relay::Piece::Whole(line) => {
            let (ready, has_pending_user) = match shared.lock() {
                Ok(s) => (s.ready, !s.pending_user_requests.is_empty()),
                Err(_) => (true, false),
            };
            let initial = !ready && codex_relay::contains(line, "\"initialize\"");
            let session_op = codex_relay::contains(line, "\"session/");
            let user_reply = has_pending_user && codex_relay::contains(line, "\"id\"");
            let message = (initial || session_op || user_reply)
                .then(|| codex_relay::parsed(line))
                .flatten();

            if let (true, Some(message)) = (initial, &message) {
                if message["method"] == "initialize"
                    && message.get("id").is_some_and(|v| !v.is_null())
                {
                    if let Ok(mut state) = shared.lock() {
                        state.init = Some(message["id"].clone());
                    }
                }
            }

            // An armed resume: this session/new goes to Grok as a session/load instead.
            let load = message
                .as_ref()
                .filter(|m| m["method"] == "session/new")
                .and_then(|m| Some((m.get("id").filter(|v| !v.is_null())?, &m["params"])))
                .and_then(|(id, params)| take_resume(&shared, &ext, id, params));
            let replaced;
            let line: &[u8] = match &load {
                Some(load) => {
                    replaced = format!("{load}\n");
                    replaced.as_bytes()
                }
                None => line,
            };

            let sent = match to.lock() {
                Ok(mut server) => server
                    .as_mut()
                    .is_some_and(|s| s.write_all(line).and_then(|()| s.flush()).is_ok()),
                Err(_) => false,
            };

            if let Some(message) = &message {
                if let Ok(mut state) = shared.lock() {
                    if message.get("method").is_none() {
                        if let Some(id) = message.get("id").filter(|v| !v.is_null()) {
                            let key = id.to_string();
                            if let Some(session) = state.pending_user_requests.remove(&key) {
                                tell(
                                    &mut state,
                                    &json!({ "extension": { "resolved": id, "session": session } }),
                                );
                            }
                        }
                    } else if let Some(method) = message["method"].as_str() {
                        let params = &message["params"];
                        let sid = params["sessionId"]
                            .as_str()
                            .filter(|s| safe_session_id(s));
                        if let Some(sid) = sid {
                            remember_session(&mut state, sid);
                        }
                        if method == "session/new" && load.is_none() {
                            if let Some(id) = message.get("id").filter(|v| !v.is_null()) {
                                if state.new_ids.len() >= TRACKED_CAP {
                                    state.new_ids.clear();
                                }
                                state.new_ids.insert(id.to_string());
                            }
                            tell(&mut state, &json!({ "extension": { "method": method } }));
                        } else if matches!(
                            method,
                            "session/load" | "session/prompt" | "session/cancel"
                        ) {
                            if method == "session/prompt" {
                                if let (Some(id), Some(sid)) =
                                    (message.get("id").filter(|v| !v.is_null()), sid)
                                {
                                    insert_bounded(
                                        &mut state.ext_prompts,
                                        id.to_string(),
                                        sid.to_owned(),
                                    );
                                }
                            }
                            if let Some(sid) = sid {
                                tell(
                                    &mut state,
                                    &json!({ "extension": { "method": method, "session": sid } }),
                                );
                            }
                        }
                    }
                }
            }
            sent
        }
        codex_relay::Piece::Part(part, end) => {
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
    if let Ok(mut server) = to.lock() {
        server.take();
    }
}

// Grok -> Extension lines. Every line except answers to `ento-` owner requests is passed to the
// extension unchanged. Server-initiated approval/question requests always reach the extension and
// are NEVER answered by this relay.
fn from_server(shared: Shared, from: impl Read, ext: ToExtension) {
    let mut input = BufReader::with_capacity(1 << 16, from);
    // Held from the first piece of an over-long line to its last, so nothing is put between.
    let mut held: Option<std::sync::MutexGuard<'_, io::Stdout>> = None;
    codex_relay::lines(&mut input, |piece| match piece {
        codex_relay::Piece::Whole(line) => {
            expire_held(&shared, &ext);
            let (ready, owners, init, tracked_replies, loading_session) = match shared.lock() {
                Ok(state) => (
                    state.ready,
                    !state.clients.is_empty(),
                    state.init.is_some(),
                    !state.new_ids.is_empty() || !state.ext_prompts.is_empty(),
                    state.held.as_ref().map(|(_, s, _)| s.clone()),
                ),
                Err(_) => (true, false, false, false, None),
            };
            let ours = codex_relay::contains(line, MARK_QUOTED);
            let answer = !ready && init && codex_relay::contains(line, "\"result\"");
            let tracked = tracked_replies
                && codex_relay::contains(line, "\"id\"")
                && (codex_relay::contains(line, "\"result\"")
                    || codex_relay::contains(line, "\"error\""))
                && (line.len() <= LOOKED || matches_tracked_id(&shared, line));
            let maybe_user_req = codex_relay::contains(line, "\"method\"")
                && codex_relay::contains(line, "\"id\"")
                && (line.len() <= LOOKED
                    || codex_relay::contains(line, "request_permission")
                    || codex_relay::contains(line, "elicitation")
                    || codex_relay::contains(line, "ask_user")
                    || codex_relay::contains(line, "ask_question")
                    || codex_relay::contains(line, "exit_plan")
                    || codex_relay::contains(line, "user_input")
                    || codex_relay::contains(line, "request_approval"));
            let critical_notice = owners
                && (codex_relay::contains(line, "\"session/request_permission\"")
                    || codex_relay::contains(line, "\"elicitation/create\"")
                    || codex_relay::contains(line, "\"stopReason\""));
            let matched_notice = owners && NOTICES.iter().any(|n| codex_relay::contains(line, n));
            if matched_notice && !critical_notice && line.len() > LOOKED {
                say(&format!(
                    "skipped oversized server notice ({} bytes)",
                    line.len()
                ));
            }
            let wanted = critical_notice || (matched_notice && line.len() <= LOOKED);
            let replay = loading_session.is_some()
                && line.len() <= LOOKED
                && codex_relay::contains(line, "\"user_message_chunk\"");
            let Some(message) = (ours || answer || tracked || maybe_user_req || wanted || replay)
                .then(|| codex_relay::parsed(line))
                .flatten()
            else {
                return put(&ext, line);
            };
            let response = message.get("method").is_none();
            if ours && response && message["id"] == RESUME_ID {
                return resumed(&shared, &ext, &message);
            }
            if ours
                && response
                && message["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with(MARK))
            {
                if let Ok(mut state) = shared.lock() {
                    tell(&mut state, &json!({ "server": message }));
                }
                return true;
            }
            let went = match loading_session
                .as_deref()
                .filter(|_| replay)
                .and_then(|session| quoted_replay(&message, session))
            {
                Some(quoted) => put(&ext, format!("{quoted}\n").as_bytes()),
                None => put(&ext, line),
            };
            if let Ok(mut state) = shared.lock() {
                let mut notify_owners = wanted;
                if let (Some(method), Some(id)) = (
                    message["method"].as_str(),
                    message.get("id").filter(|id| !id.is_null()),
                ) {
                    if is_user_wait_method(method) {
                        let sid = message["params"]["sessionId"]
                            .as_str()
                            .filter(|s| safe_session_id(s))
                            .or_else(|| {
                                (state.sessions.len() == 1)
                                    .then(|| state.sessions[0].as_str())
                            })
                            .unwrap_or_default()
                            .to_owned();
                        insert_bounded(&mut state.pending_user_requests, id.to_string(), sid);
                        notify_owners = true;
                    }
                }
                if response {
                    if let Some(id) = message.get("id").filter(|id| !id.is_null()) {
                        let key = id.to_string();
                        if state.new_ids.remove(&key) {
                            if let Some(sid) = message["result"]["sessionId"].as_str() {
                                remember_session(&mut state, sid);
                            }
                            notify_owners = true;
                        }
                        if state.ext_prompts.remove(&key).is_some() {
                            notify_owners = true;
                        }
                    }
                }
                if notify_owners {
                    tell(&mut state, &json!({ "server": message }));
                }
                if answer
                    && response
                    && message.get("result").is_some()
                    && state.init.as_ref() == message.get("id")
                {
                    state.ready = true;
                    tell(&mut state, &json!({ "relay": { "ready": true } }));
                }
            }
            went
        }
        codex_relay::Piece::Part(part, end) => {
            if held.is_none() {
                held = ext.lock().ok();
            }
            let went = held
                .as_mut()
                .is_some_and(|out| out.write_all(part).and_then(|()| out.flush()).is_ok());
            if end {
                held = None;
            }
            went
        }
    });
}

// Grok answered the relay's own `session/load`: the extension's held `session/new` is answered
// with the loaded session's id (or Grok's error), and owners are told.
fn resumed(shared: &Shared, ext: &ToExtension, message: &Value) -> bool {
    let reply = {
        let Ok(mut state) = shared.lock() else {
            return true;
        };
        let Some((id, session, _)) = state.held.take() else {
            return true;
        };
        let (reply, note) = match message.get("error") {
            Some(error) => (
                json!({ "jsonrpc": "2.0", "id": id, "error": error }),
                json!({ "resume": { "failed": session, "error": error } }),
            ),
            None => {
                let mut result = message.get("result").filter(|r| r.is_object()).cloned().unwrap_or_else(|| json!({}));
                result["sessionId"] = json!(session);
                remember_session(&mut state, &session);
                (
                    json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    json!({ "resume": { "loaded": session } }),
                )
            }
        };
        tell(&mut state, &note);
        reply
    };
    put(ext, format!("{reply}\n").as_bytes())
}

// One owner on the local endpoint. Its first line must be the secret token; nothing is sent
// before. Every subsequent line is a `resume` op or is checked by `validate_owner_request`,
// refusing all answers and all non-allowlisted methods. An accepted line is acknowledged with
// `{"sent": {id, method}}` once written to Grok.
fn owner(stream: Stream, token: &str, shared: Shared, to: ToServer, ext: ToExtension) {
    let mut link = Link::new(stream);
    match codex_relay::read_line_bounded(&mut link.recv, 256) {
        codex_relay::LineRead::Line(first) if first.trim_end() == token => {}
        _ => return,
    }
    let (send, queue) = mpsc::sync_channel::<String>(BEHIND);
    let me = {
        let Ok(mut state) = shared.lock() else {
            return;
        };
        state.next += 1;
        let me = state.next;
        let _ = send.try_send(format!(
            "{}\n",
            json!({ "relay": { "ready": state.ready, "sessions": state.sessions } })
        ));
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
        let line = match codex_relay::read_line_bounded(&mut link.recv, OWNER_LINE) {
            codex_relay::LineRead::Eof => break,
            codex_relay::LineRead::TooLong => {
                refuse(&Value::Null, "A line is longer than the relay accepts");
                continue;
            }
            codex_relay::LineRead::BadUtf8 => {
                refuse(&Value::Null, "A line is not valid UTF-8");
                continue;
            }
            codex_relay::LineRead::Line(line) => line,
        };
        if line.trim().is_empty() {
            continue;
        }
        let Some(mut message) = codex_relay::parsed(line.as_bytes()) else {
            refuse(&Value::Null, "A line that is not a JSON object");
            continue;
        };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        if message.get("op").is_some() {
            match (message["op"].as_str(), resume_op(&message)) {
                (Some("resume"), Ok((session, cwd))) => {
                    expire_held(&shared, &ext);
                    if let Ok(mut state) = shared.lock() {
                        let armed = json!({ "armed": { "sessionId": session } });
                        state.resume = Some((session, cwd, Instant::now()));
                        let _ = send.try_send(format!("{armed}\n"));
                    }
                }
                (Some("resume"), Err(why)) => refuse(&id, why),
                _ => refuse(&id, "The only op is resume"),
            }
            continue;
        }
        let ready = shared.lock().map(|s| s.ready).unwrap_or(false);
        if let Err(why) = validate_owner_request(&message, ready) {
            refuse(&id, why);
            continue;
        }
        // A board prompt is shown in the panel only after writing it to Grok succeeds.
        let shown = (message["method"] == "session/prompt").then(|| {
            let session = message["params"]["sessionId"].as_str().unwrap_or_default();
            board_prompt_chunk(session, &prompt_shown(&message))
        });
        if let Some(fields) = message.as_object_mut() {
            fields.remove("quote");
        }
        message["jsonrpc"] = json!("2.0");
        let text = format!("{message}\n");
        let sent = match to.lock() {
            Ok(mut server) => server
                .as_mut()
                .is_some_and(|s| s.write_all(text.as_bytes()).and_then(|()| s.flush()).is_ok()),
            Err(_) => false,
        };
        if sent {
            if let Some(shown) = shown {
                put(&ext, format!("{shown}\n").as_bytes());
            }
            let _ = send.try_send(format!("{}\n", json!({ "sent": { "id": id, "method": message["method"] } })));
        } else {
            refuse(&id, "The server has gone");
        }
    }
    if let Ok(mut state) = shared.lock() {
        state.clients.retain(|(n, _)| *n != me);
    }
}

/// Where a window's Grok relay announces its endpoint: `<ENTOMATICA_HOME>/grok-relay/<window>.json`.
pub fn announced(window: u32) -> Result<PathBuf> {
    Ok(home::folder(FOLDER)?.join(format!("{window}.json")))
}

/// Read and validate the relay announcement for `window`.
pub fn read_announcement(window: u32) -> Result<RelayAnnouncement> {
    let file = announced(window)?;
    let text = fs::read_to_string(&file).with_context(|| {
        format!(
            "no relay has said that it serves window {window} ({} is missing)",
            file.display()
        )
    })?;
    let info: RelayAnnouncement =
        serde_json::from_str(&text).context("the relay's note is damaged")?;
    ensure!(
        info.window == window,
        "the relay's note names another window"
    );
    ensure!(
        !info.name.is_empty() && !info.token.is_empty(),
        "the relay's note is damaged"
    );
    Ok(info)
}

struct Served {
    file: PathBuf,
    token: String,
    #[cfg(unix)]
    socket: PathBuf,
}

impl Served {
    // Remove only what this relay instance announced: a newer relay started for the same window
    // keeps its own announcement intact.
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

fn serve(shared: &Shared, to: &ToServer, ext: &ToExtension) -> Result<Served> {
    let window = program::parent_id().context("the window that started this program cannot be found")?;
    let file = announced(window)?;
    let token = wire::secret()?;
    let tag = wire::secret()?;
    #[cfg(windows)]
    let (name, listener) = {
        let name = format!("entomatica-grok-{tag}");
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
    let record = RelayAnnouncement {
        relay: std::process::id(),
        window,
        name,
        token: token.clone(),
    };
    let staged = file.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&staged, serde_json::to_string(&record)?)?;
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
    let (shared, to, ext, kept) = (shared.clone(), to.clone(), ext.clone(), token.clone());
    thread::spawn(move || {
        let mut errors = 0u32;
        for stream in listener.incoming() {
            let stream = match stream {
                Ok(stream) => {
                    errors = 0;
                    stream
                }
                Err(err) => {
                    if !codex_relay::accept_backoff(&err, &mut errors, say) {
                        break;
                    }
                    continue;
                }
            };
            let (shared, to, ext, token) = (shared.clone(), to.clone(), ext.clone(), kept.clone());
            thread::spawn(move || owner(stream, &token, shared, to, ext));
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
    let ext: ToExtension = Arc::new(Mutex::new(io::stdout()));
    // If announcing the local endpoint fails, extension traffic still passes unchanged.
    let served = match serve(&shared, &to, &ext) {
        Ok(served) => Some(served),
        Err(error) => {
            say(&format!(
                "the board cannot reach Grok's panel in this window: {error:#}"
            ));
            None
        }
    };
    {
        let (shared, to, ext) = (shared.clone(), to.clone(), ext.clone());
        thread::spawn(move || from_extension(shared, to, ext));
    }
    let (done, passed) = mpsc::channel();
    {
        let shared = shared.clone();
        thread::spawn(move || {
            from_server(shared, from, ext);
            let _ = done.send(());
        });
    }
    let status = wrap::wait(child);
    if let Some(served) = &served {
        served.clean();
    }
    let _ = passed.recv_timeout(Duration::from_secs(3));
    wrap::code(status)
}

/// Connect to the Grok relay serving `window` and authenticate with its per-user token.
pub fn connect(window: u32) -> Result<Link> {
    let info = read_announcement(window)?;
    link(&info, &info.token)
}

/// Connect to the Grok relay serving `window` using an explicit token (useful for verifying
/// authentication refusal in tests).
pub fn connect_with_token(window: u32, token: &str) -> Result<Link> {
    link(&read_announcement(window)?, token)
}

fn link(info: &RelayAnnouncement, token: &str) -> Result<Link> {
    #[cfg(windows)]
    let stream = Stream::connect(info.name.as_str().to_ns_name::<GenericNamespaced>()?);
    #[cfg(unix)]
    let stream = Stream::connect(Path::new(&info.name).to_fs_name::<GenericFilePath>()?);
    let stream = stream.context("the relay that said it serves this window has gone")?;
    let mut link = Link::new(stream);
    link.send.write_all(format!("{token}\n").as_bytes())?;
    link.send.flush()?;
    Ok(link)
}

// ---------------------------------------------------------------------------
// Persistent panel owner (`panel ID --window PID` for Grok tasks)
// ---------------------------------------------------------------------------

/// How often the board is looked at for a stop request.
const EVERY: Duration = Duration::from_millis(500);
/// How long the extension has for its own `initialize` to be answered by the server.
const INITIALIZED: Duration = Duration::from_secs(15);
/// How long the server has to answer a start request (`session/new`).
const ANSWERED: Duration = Duration::from_secs(30);
/// How long a resumed session has to open before its prompt is given up.
const OPENED: Duration = Duration::from_secs(30);
/// How long the server has to finish a cancelled turn after `session/cancel`.
const STOPPED: Duration = Duration::from_secs(15);
/// The longest line taken from the window.
const LONGEST: usize = 1 << 20;
/// The longest line taken from the relay.
const RELAYED: usize = 64 << 20;
/// Upper bound on streamed assistant reply text kept for turn-end summaries.
const REPLY_CAP: usize = 64 << 10;

/// What the owner says when the window's Grok does not run through the relay.
pub const NO_RELAY: &str = "Grok's panel in this window does not run through entomatica-grok";
/// What the timeline says when a resumed session did not open in time.
pub const UNOPENED: &str =
    "Grok's panel did not open the conversation within 30 seconds, so its prompt was not sent";
/// What the timeline says when a cancel was not confirmed.
pub const UNANSWERED: &str = "Grok did not confirm within 15 seconds that the turn was cancelled, so it may still be running in Grok's panel";

fn forward(path: &Path) -> String {
    plain(path).to_string_lossy().replace('\\', "/")
}

fn request_id_key(id: &Value) -> Option<String> {
    match id {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn opened() -> Duration {
    env::var("ENTOMATICA_GROK_OPEN_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(OPENED, Duration::from_millis)
}

fn brief_note(db: &Board, task: &Task) -> String {
    let project = task.isolated.then(|| forward(&db.project));
    let id = task.id;
    format!(
        "{} This conversation runs in Grok's panel, which does not tell the board's command \
         which task it is. Run each of that command's lines with the environment variable \
         ENTOMATICA_TASK set to {id} (in PowerShell  $env:ENTOMATICA_TASK='{id}';  before it, in sh  \
         ENTOMATICA_TASK={id}  before it), so that the board answers you as task #{id} and not as \
         the user.",
        hooks::brief(db, id, project.as_deref())
    )
}

fn wait_line(method: &str) -> &'static str {
    if codex_relay::contains_ascii_ci(method, "exit_plan") {
        "Has a plan for you to approve in Grok's panel"
    } else if codex_relay::contains_ascii_ci(method, "ask_user")
        || codex_relay::contains_ascii_ci(method, "ask_question")
        || codex_relay::contains_ascii_ci(method, "user_input")
    {
        "Asked you something in Grok's panel"
    } else {
        "Waiting for your approval in Grok's panel"
    }
}

fn append_reply(buf: &mut String, chunk: &str) {
    buf.push_str(chunk);
    if buf.len() > REPLY_CAP {
        let mut drop_at = buf.len() - REPLY_CAP;
        while drop_at < buf.len() && !buf.is_char_boundary(drop_at) {
            drop_at += 1;
        }
        buf.drain(..drop_at);
    }
}

enum Heard {
    Window(Option<String>),
    Relay(Option<Value>),
}

/// How an attempt ends, with the word the last line gives for it and why.
enum End {
    /// A stop the user asked for. Review.
    Stopped(String, &'static str),
    /// It failed, or was cut off. Failed.
    Interrupted(String, &'static str),
    /// It ended with no turn running. Review.
    Closed(String, &'static str),
}

struct Owner<'a> {
    db: &'a mut Board,
    claim: &'a Claim,
    to: Pipe,
    out: Arc<Mutex<Box<dyn Write + Send>>>,
    heard: Receiver<Heard>,
    next: u64,
    /// The owner's requests not yet answered, by id: what each was (`"start"` or `"prompt"`).
    asked: HashMap<String, &'static str>,
    /// Answers that a step of the start waits for.
    answers: HashMap<String, std::result::Result<Value, String>>,
    ready: bool,
    /// Session ids the relay reported in its greeting.
    relay_sessions: Vec<String>,
    /// The session bound to this task.
    session: String,
    /// Whether the panel has this session open (new session, listed in greeting, resume loaded, or seen in extension traffic).
    seen: bool,
    /// Error from `resume.failed` for this session.
    resume_failed: Option<String>,
    busy: bool,
    /// In-flight owner-initiated `session/prompt` request id.
    prompt_id: Option<String>,
    /// A window-requested `{"send": ...}` awaiting relay `sent`/`refused` acknowledgement.
    pending_send: Option<String>,
    /// Open server-initiated user-wait requests (approvals, questions, plans, elicitations).
    questions: HashSet<String>,
    reply: String,
    announced: bool,
    interrupting: Option<Instant>,
    looked: Option<Instant>,
}

impl Owner<'_> {
    fn emit(&self, line: &Value) {
        if let Ok(mut out) = self.out.lock() {
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        }
    }

    fn step_line(&mut self, text: &str) {
        let _ = self.db.stepped(
            self.claim.id,
            self.claim.attempt,
            &Step {
                text: text.to_owned(),
                fold: None,
            },
        );
    }

    fn record(&mut self, told: &Told) {
        let _ = self
            .db
            .hooked(self.claim.id, self.claim.attempt, &told.hooked());
    }

    fn working(&mut self) {
        self.record(&Told {
            attention: Some("working"),
            line: Some("Working in Grok's panel".to_owned()),
            note: json!({ "event": "PanelState", "state": "running", "panel": true }).to_string(),
            turn: Some(false),
            ..Told::default()
        });
    }

    // Its panel has the conversation open again, and this attempt gives it nothing to say: it waits
    // for the user. Whatever it already said of itself stands (Board::hooked).
    fn reopened(&mut self) {
        self.record(&Told {
            reopened: true,
            note: json!({ "event": "PanelState", "state": "idle", "panel": true }).to_string(),
            ..Told::default()
        });
    }

    fn waiting(&mut self, method: &str) {
        let line = wait_line(method);
        let mut told = hooks::told("grok", &json!({ "hook_event_name": "PermissionRequest" }));
        told.step = Some(Step {
            text: line.to_owned(),
            fold: None,
        });
        told.line = Some(line.to_owned());
        told.session = None;
        told.turn = Some(false);
        told.stop = false;
        told.note = json!({
            "event": "PanelState",
            "state": "waiting",
            "request": method,
            "panel": true,
        })
        .to_string();
        self.record(&told);
    }

    fn event(&mut self, event: Value) {
        let mut told = hooks::told("grok", &event);
        told.session = None;
        told.note = {
            let mut note: Value = serde_json::from_str(&told.note).unwrap_or_else(|_| json!({}));
            note["panel"] = json!(true);
            note.to_string()
        };
        self.record(&told);
    }

    fn send_line(&mut self, value: &Value) -> bool {
        let line = format!("{value}\n");
        self.to
            .write_all(line.as_bytes())
            .and_then(|()| self.to.flush())
            .is_ok()
    }

    fn next_id(&mut self) -> String {
        self.next += 1;
        format!("{MARK}{}-{}", std::process::id(), self.next)
    }

    // One marked request to the Grok ACP server through the relay.
    fn ask(&mut self, method: &str, params: Value, what: &'static str) -> String {
        let id = self.next_id();
        let line = json!({ "id": id, "method": method, "params": params });
        if !self.send_line(&line) {
            self.answers
                .insert(id.clone(), Err("the relay has gone".to_owned()));
        } else {
            self.asked.insert(id.clone(), what);
        }
        id
    }

    // Send an owner `session/prompt` (with `quote` so the panel shows only the user's words).
    // Returns Err if writing to the relay failed immediately.
    fn ask_prompt(&mut self, body: &str, quote: &str) -> std::result::Result<String, &'static str> {
        let id = self.next_id();
        let msg = json!({
            "id": id,
            "method": "session/prompt",
            "quote": quote,
            "params": {
                "sessionId": self.session,
                "prompt": [{ "type": "text", "text": body }],
            },
        });
        if !self.send_line(&msg) {
            return Err("the relay has gone");
        }
        self.asked.insert(id.clone(), "prompt");
        Ok(id)
    }

    fn arm_resume(&mut self, session: &str, cwd: Option<&str>) -> bool {
        let mut msg = json!({ "op": "resume", "sessionId": session });
        if let Some(dir) = cwd {
            msg["cwd"] = json!(dir);
        }
        self.send_line(&msg)
    }

    // The next thing heard, or a look at the board for a stop. Returns an end when the attempt
    // is over.
    fn step(&mut self, wait: Duration) -> Option<End> {
        let due = self.looked.is_none_or(|at| at.elapsed() >= EVERY);
        if self.interrupting.is_none() && due {
            self.looked = Some(Instant::now());
            if self
                .db
                .stop_asked(self.claim.id, self.claim.attempt)
                .unwrap_or(false)
            {
                if let Some(end) = self.stop() {
                    return Some(end);
                }
            }
        }
        if self.interrupting.is_some_and(|at| at.elapsed() >= STOPPED) {
            self.step_line(UNANSWERED);
            return Some(End::Stopped(UNANSWERED.to_owned(), "unanswered"));
        }
        match self.heard.recv_timeout(wait.min(EVERY)) {
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) | Ok(Heard::Window(None)) => {
                Some(self.gone(true))
            }
            Ok(Heard::Relay(None)) => Some(self.gone(false)),
            Ok(Heard::Window(Some(line))) => self.window(&line),
            Ok(Heard::Relay(Some(message))) => self.relayed(message),
        }
    }

    // A stop sends the ACP `session/cancel` notice (no `id`) when a turn is running.
    fn stop(&mut self) -> Option<End> {
        if self.busy && !self.session.is_empty() {
            let cancel = json!({
                "method": "session/cancel",
                "params": { "sessionId": self.session },
            });
            if !self.send_line(&cancel) {
                return Some(self.gone(false));
            }
            self.interrupting = Some(Instant::now());
            return None;
        }
        let why = if self.busy {
            "you asked with entomatica stop. Grok had not named the session yet, so nothing could be cancelled: stop it in Grok's panel"
        } else {
            "you asked with entomatica stop. No turn was running, so nothing was interrupted"
        };
        self.step_line(&format!("Stopped: {why}"));
        Some(End::Stopped(why.to_owned(), "stopped"))
    }

    // The window or the relay went away.
    fn gone(&mut self, window: bool) -> End {
        let (who, how) = if window {
            ("The editor window went away", "went")
        } else {
            ("Grok's server in the editor window went away", "gone")
        };
        if self.busy || !self.questions.is_empty() || self.prompt_id.is_some() {
            let why = format!("{who} in the middle of a turn, so that turn was cut off");
            self.step_line(&format!("Interrupted: {why}"));
            End::Interrupted(why, how)
        } else {
            let why =
                format!("{who} while no turn was running. A new start carries the conversation on");
            self.step_line(&format!("Closed in Grok's panel: {why}"));
            End::Closed(why, how)
        }
    }

    fn window(&mut self, line: &str) -> Option<End> {
        if line.trim().is_empty() {
            return None;
        }
        let Ok(said) = serde_json::from_str::<Value>(line.trim()) else {
            self.emit(&json!({ "error": "A line that is not JSON was passed over" }));
            return None;
        };
        if let Some(text) = said.get("send") {
            let Some(text) = text.as_str().map(str::trim).filter(|t| !t.is_empty()) else {
                self.emit(&json!({ "error": "A line to send is text" }));
                return None;
            };
            let refused = if self.session.is_empty() || !self.seen {
                Some("Grok's panel has not opened this task's conversation yet, so nothing was sent")
            } else if self.busy || self.prompt_id.is_some() {
                Some("A turn is running in Grok's panel. Nothing was sent: send it when the turn is over, or type it in the panel")
            } else if !self.questions.is_empty() {
                Some("Grok's panel is waiting for your answer. Nothing was sent: answer it in the panel first")
            } else {
                None
            };
            if let Some(why) = refused {
                self.emit(&json!({ "error": why }));
                return None;
            }
            let id = match self.ask_prompt(text, text) {
                Ok(id) => id,
                Err(why) => {
                    self.emit(&json!({ "error": format!("Nothing was sent: {why}") }));
                    return None;
                }
            };
            self.prompt_id = Some(id.clone());
            self.pending_send = Some(id);
            self.busy = true;
            self.reply.clear();
            self.announced = true;
            self.event(json!({ "hook_event_name": "UserPromptSubmit", "prompt": text }));
            return None;
        }
        if said.get("op").and_then(Value::as_str) == Some("resume") || said.get("resume").is_some() {
            let candidate = if said.get("op").and_then(Value::as_str) == Some("resume") {
                said.get("sessionId").and_then(Value::as_str)
            } else if let Some(s) = said["resume"].as_str() {
                Some(s)
            } else if said["resume"] == true && !self.session.is_empty() {
                Some(self.session.as_str())
            } else {
                None
            };
            let Some(target) = candidate.map(str::to_owned) else {
                self.emit(&json!({ "error": "A resume must name a session id" }));
                return None;
            };
            let mut probe = json!({ "op": "resume", "sessionId": target });
            if let Some(cwd) = said.get("cwd") {
                probe["cwd"] = cwd.clone();
            }
            let (target, cwd) = match resume_op(&probe) {
                Ok(parsed) => parsed,
                Err(why) => {
                    self.emit(&json!({ "error": why }));
                    return None;
                }
            };
            if !self.session.is_empty() && target != self.session {
                self.emit(&json!({ "error": "This task already owns another Grok session" }));
                return None;
            }
            if !self.arm_resume(&target, cwd.as_deref()) {
                self.emit(&json!({ "error": "Could not arm resume: the relay has gone" }));
            }
            return None;
        }
        if let Some(how) = said.get("end").and_then(Value::as_str) {
            let why = said
                .get("why")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|w| !w.is_empty());
            let end = match how {
                "stopped" => {
                    End::Stopped(why.unwrap_or("the turn was cancelled").to_owned(), "stopped")
                }
                "failed" => {
                    End::Interrupted(why.unwrap_or("the turn failed").to_owned(), "failed")
                }
                "gone" => End::Interrupted(
                    why.unwrap_or("Grok's panel no longer has the conversation")
                        .to_owned(),
                    "gone",
                ),
                "closed" => {
                    End::Closed(why.unwrap_or("the conversation was closed").to_owned(), "closed")
                }
                _ => {
                    self.emit(&json!({ "error": "An end is stopped, failed, gone or closed" }));
                    return None;
                }
            };
            let text = match &end {
                End::Stopped(why, _) => format!("Stopped in Grok's panel: {why}"),
                End::Interrupted(why, _) => format!("Interrupted: {why}"),
                End::Closed(why, _) => format!("Closed in Grok's panel: {why}"),
            };
            self.step_line(&text);
            return Some(end);
        }
        self.emit(&json!({ "error": "A line sends a prompt, resumes a session, or ends the attempt" }));
        None
    }

    fn finish_turn(&mut self, answer: std::result::Result<Value, String>) -> Option<End> {
        self.busy = false;
        self.prompt_id = None;
        self.pending_send = None;
        self.questions.clear();
        self.announced = false;
        match answer {
            Ok(result) => {
                let reason = result["stopReason"].as_str().unwrap_or("end_turn");
                match reason {
                    "cancelled" => self.event(json!({ "hook_event_name": "Interrupt" })),
                    "refusal" => self.event(json!({
                        "hook_event_name": "StopFailure",
                        "error": "Grok refused the turn",
                        "last_assistant_message": self.reply,
                    })),
                    _ => {
                        let reply = std::mem::take(&mut self.reply);
                        self.event(json!({
                            "hook_event_name": "Stop",
                            "last_assistant_message": reply,
                        }));
                    }
                }
            }
            Err(error) => {
                if self.interrupting.is_none() {
                    self.event(json!({
                        "hook_event_name": "StopFailure",
                        "error": error,
                        "last_assistant_message": self.reply,
                    }));
                }
            }
        }
        if self.interrupting.is_some() {
            let why = "you asked with entomatica stop, and Grok cancelled the turn";
            self.step_line(&format!("Stopped: {why}"));
            return Some(End::Stopped(why.to_owned(), "stopped"));
        }
        None
    }

    fn relayed(&mut self, message: Value) -> Option<End> {
        if let Some(relay) = message.get("relay") {
            if let Some(ready) = relay["ready"].as_bool() {
                self.ready = ready;
            }
            if let Some(sessions) = relay["sessions"].as_array() {
                self.relay_sessions = sessions
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                if !self.session.is_empty()
                    && self.relay_sessions.iter().any(|s| s == &self.session)
                {
                    self.seen = true;
                }
            }
            return None;
        }
        if let Some(sent) = message.get("sent") {
            if let Some(id) = sent["id"].as_str() {
                if self.pending_send.as_deref() == Some(id) {
                    self.pending_send = None;
                    self.emit(&json!({ "sent": { "session": self.session, "id": id } }));
                }
            }
            return None;
        }
        if let Some(refused) = message.get("refused") {
            let id = refused["id"].as_str().unwrap_or_default().to_owned();
            let why = refused["why"]
                .as_str()
                .unwrap_or("refused by the relay")
                .to_owned();
            if id.is_empty() && self.interrupting.is_some() {
                self.step_line(&format!("Grok did not cancel the turn: {why}"));
                return None;
            }
            return self.answered(&id, Err(why));
        }
        if let Some(resume) = message.get("resume") {
            if let Some(loaded) = resume["loaded"].as_str() {
                if !self.session.is_empty() && loaded == self.session {
                    self.seen = true;
                    self.resume_failed = None;
                }
            } else if let Some(failed) = resume["failed"].as_str() {
                if !self.session.is_empty() && failed == self.session {
                    let msg = resume["error"]["message"]
                        .as_str()
                        .unwrap_or("Grok could not load the resumed session");
                    self.resume_failed = Some(msg.to_owned());
                }
            }
            return None;
        }
        if let Some(ext) = message.get("extension") {
            if let Some(resolved) = ext.get("resolved") {
                let sid = ext["session"].as_str().unwrap_or_default();
                if !sid.is_empty() && !self.session.is_empty() && sid != self.session {
                    return None;
                }
                let was = request_id_key(resolved).is_some_and(|key| self.questions.remove(&key));
                if was && self.questions.is_empty() {
                    if self.busy {
                        self.working();
                    } else {
                        self.record(&Told {
                            attention: Some("idle"),
                            line: Some("Ready in Grok's panel".to_owned()),
                            note: json!({ "event": "PanelState", "state": "idle", "panel": true })
                                .to_string(),
                            turn: None,
                            stop: false,
                            ..Told::default()
                        });
                    }
                }
                return None;
            }
            if let Some(method) = ext["method"].as_str() {
                let sid = ext["session"].as_str();
                if !self.session.is_empty() && sid == Some(self.session.as_str()) {
                    self.seen = true;
                    if method == "session/prompt" && !self.busy {
                        self.busy = true;
                        self.reply.clear();
                        if !std::mem::take(&mut self.announced) {
                            self.working();
                        }
                    }
                }
            }
            return None;
        }
        let Some(server) = message.get("server") else {
            return None;
        };
        if server.get("method").is_none() {
            let id = request_id_key(&server["id"]).unwrap_or_default();
            let answer = match server.get("result") {
                Some(result) => Ok(result.clone()),
                None => Err(server["error"]["message"]
                    .as_str()
                    .unwrap_or("Grok refused it")
                    .to_owned()),
            };
            if self.asked.contains_key(&id) {
                return self.answered(&id, answer);
            }
            // Extension-initiated session/prompt completion.
            if self.busy
                && !self.session.is_empty()
                && (server["result"]["stopReason"].is_string()
                    || (server.get("error").is_some() && self.prompt_id.is_none()))
            {
                return self.finish_turn(answer);
            }
            return None;
        }
        let method = server["method"].as_str().unwrap_or_default();
        let params = &server["params"];
        let event_session = params["sessionId"].as_str();
        let asks = server.get("id").filter(|id| !id.is_null());
        if let Some(id) = asks {
            if is_user_wait_method(method) {
                let mine = !self.session.is_empty()
                    && (event_session == Some(self.session.as_str())
                        || (event_session.is_none()
                            && (self.busy || self.relay_sessions.len() <= 1)));
                if mine {
                    if let Some(key) = request_id_key(id) {
                        // NEVER answer approvals, permissions, questions, or plans — only mark
                        // the card waiting on the user in Grok's panel.
                        if self.questions.insert(key) {
                            self.waiting(method);
                        }
                    }
                }
            }
            return None;
        }
        if method == "session/update"
            && !self.session.is_empty()
            && event_session == Some(self.session.as_str())
            && self.busy
        {
            let update = &params["update"];
            if update["sessionUpdate"] == "agent_message_chunk"
                && update["content"]["type"].as_str().unwrap_or("text") == "text"
            {
                if let Some(text) = update["content"]["text"].as_str() {
                    append_reply(&mut self.reply, text);
                }
            }
        }
        None
    }

    fn answered(&mut self, id: &str, answer: std::result::Result<Value, String>) -> Option<End> {
        let Some(what) = self.asked.remove(id) else {
            return None;
        };
        match what {
            "prompt" => {
                if self.pending_send.as_deref() == Some(id) && answer.is_err() {
                    let why = answer.as_ref().err().cloned().unwrap_or_default();
                    self.pending_send = None;
                    self.emit(&json!({ "error": format!("Grok did not take the line: {why}") }));
                }
                return self.finish_turn(answer);
            }
            _ => {
                self.answers.insert(id.to_owned(), answer);
            }
        }
        None
    }

    fn until(
        &mut self,
        within: Duration,
        done: impl Fn(&Self) -> bool,
    ) -> std::result::Result<bool, End> {
        let deadline = Instant::now() + within;
        loop {
            if done(self) {
                return Ok(true);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            if let Some(end) = self.step(left) {
                return Err(end);
            }
        }
    }

    fn answer(
        &mut self,
        method: &str,
        params: Value,
    ) -> std::result::Result<Value, std::result::Result<String, End>> {
        let id = self.ask(method, params, "start");
        match self.until(ANSWERED, |o| o.answers.contains_key(&id)) {
            Err(end) => Err(Err(end)),
            Ok(false) => Err(Ok(format!(
                "Grok did not answer {method} within 30 seconds"
            ))),
            Ok(true) => self
                .answers
                .remove(&id)
                .unwrap_or_else(|| Err(String::new()))
                .map_err(|why| Ok(format!("Grok refused {method}: {why}"))),
        }
    }
}

struct Opening {
    task: Task,
    folder: String,
    prompt: Option<String>,
}

/// Adopt the Grok panel task `id`, which `start ID` set aside, for the editor window whose
/// extension host is process `window`, and own it until the attempt ends. Returns 0 once the end
/// is recorded.
pub(crate) fn run(db: &mut Board, id: u32, window: u32) -> Result<u8> {
    home::require(db)?;
    let task = db.task(id)?;
    ensure!(
        task.provider == "grok",
        "Task #{id} runs on {}, not on Grok",
        if task.provider.is_empty() {
            "no provider"
        } else {
            task.provider.as_str()
        }
    );
    ensure!(
        task.place == "panel",
        "Task #{id} opens in {}, not in a panel. Change where it opens with  entomatica edit {id} --place panel",
        task.place
    );
    let Some(key) = db.ticket_for(id, "grok")? else {
        bail!(
            "Task #{id} is not waiting for an editor (it is {}). Set it aside for one with  entomatica start {id}",
            task.state
        );
    };
    let link = connect(window).map_err(|why| {
        anyhow::anyhow!(
            "{NO_RELAY} ({why:#}). Connect Grok's panel to Entomatica, restart Grok so that it starts again through entomatica-grok, then open task #{id} again. If no editor opens it within two minutes, it returns to Queued"
        )
    })?;
    run_with_link(db, id, window, &key, link, io::stdin(), io::stdout())
}

fn run_with_link(
    db: &mut Board,
    id: u32,
    window: u32,
    key: &str,
    link: Link,
    input: impl Read + Send + 'static,
    out: impl Write + Send + 'static,
) -> Result<u8> {
    ensure!(
        home::key_take(key, db, id)?,
        "Task #{id}'s start was not set aside by this user on this computer. Nothing was opened"
    );
    let claim = db.take(id, key)?;
    let _ = db.listens(&claim, "grok");
    let opening = (|| -> Result<Opening> {
        let mut task = db.task(id)?;
        let folder = forward(&checkout(&db.project, &claim)?);
        task.attempt = claim.attempt;
        let own = !db.opening(id, claim.attempt, "")?.trim().is_empty();
        let prompt = if task.session.is_empty() || own {
            db.prompt_once(id, claim.attempt)?
                .map(|p| p.trim().to_owned())
        } else {
            None
        };
        Ok(Opening {
            task,
            folder,
            prompt,
        })
    })();
    let opening = match opening {
        Ok(opening) => opening,
        Err(error) => {
            let _ = db.finished(&claim, None);
            return Err(error.context(format!("task #{id} could not start")));
        }
    };
    let out: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(Box::new(out)));
    let emit = |line: &Value| {
        if let Ok(mut w) = out.lock() {
            let _ = writeln!(w, "{line}");
            let _ = w.flush();
        }
    };
    let text = |value: &str| (!value.is_empty()).then(|| value.to_owned());
    let task = &opening.task;
    emit(&json!({
        "ready": {
            "task": id,
            "attempt": claim.attempt,
            "title": task.title,
            "folder": opening.folder,
            "project": forward(&db.project),
            "worktree": task.isolated,
            "prompt": opening.prompt.clone().unwrap_or_default(),
            "model": text(&task.model),
            "effort": text(&task.effort),
            "conversation": text(&task.session),
            "permission": task.permission,
            "permission_note": MODE,
            "window": window,
        }
    }));
    let (to_owner, heard) = mpsc::channel::<Heard>();
    {
        let to_owner = to_owner.clone();
        let out = out.clone();
        thread::spawn(move || {
            let mut input = BufReader::new(input);
            loop {
                match codex_relay::read_line_bounded(&mut input, LONGEST) {
                    codex_relay::LineRead::Eof => break,
                    codex_relay::LineRead::TooLong => {
                        if let Ok(mut w) = out.lock() {
                            let _ = writeln!(
                                w,
                                "{}",
                                json!({ "error": "A line from the window was too long and was skipped" })
                            );
                            let _ = w.flush();
                        }
                        continue;
                    }
                    codex_relay::LineRead::BadUtf8 => {
                        if let Ok(mut w) = out.lock() {
                            let _ = writeln!(
                                w,
                                "{}",
                                json!({ "error": "A line from the window was not valid UTF-8 and was skipped" })
                            );
                            let _ = w.flush();
                        }
                        continue;
                    }
                    codex_relay::LineRead::Line(line) => {
                        if to_owner.send(Heard::Window(Some(line))).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = to_owner.send(Heard::Window(None));
        });
    }
    let Link { recv, send } = link;
    thread::spawn(move || {
        let mut recv = recv;
        loop {
            match codex_relay::read_line_bounded(&mut recv, RELAYED) {
                codex_relay::LineRead::Eof => break,
                codex_relay::LineRead::TooLong | codex_relay::LineRead::BadUtf8 => continue,
                codex_relay::LineRead::Line(line) => {
                    let Ok(message) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    if to_owner.send(Heard::Relay(Some(message))).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = to_owner.send(Heard::Relay(None));
    });
    let fresh = opening.task.session.is_empty();
    let mut sent = false;
    let end = {
        let mut owner = Owner {
            db: &mut *db,
            claim: &claim,
            to: send,
            out: out.clone(),
            heard,
            next: 0,
            asked: HashMap::new(),
            answers: HashMap::new(),
            ready: false,
            relay_sessions: Vec::new(),
            session: String::new(),
            seen: false,
            resume_failed: None,
            busy: false,
            prompt_id: None,
            pending_send: None,
            questions: HashSet::new(),
            reply: String::new(),
            announced: false,
            interrupting: None,
            looked: None,
        };
        begin(&mut owner, &opening, &mut sent).unwrap_or_else(|end| end)
    };
    let (code, how, why, said) = match &end {
        End::Stopped(why, how) => (None, *how, why.clone(), format!("stopped: {why}")),
        End::Interrupted(why, how) => (None, *how, why.clone(), format!("interrupted: {why}")),
        End::Closed(why, how) => (
            Some(0),
            *how,
            why.clone(),
            format!("closed in Grok's panel: {why}"),
        ),
    };
    let mut stopped = db.stop_asked(id, claim.attempt).unwrap_or(false);
    if matches!(end, End::Stopped(..)) && !stopped {
        db.stopping(&claim)?;
        stopped = true;
    }
    let state = if code == Some(0) || stopped {
        "review"
    } else {
        "failed"
    };
    db.ended(&claim, code, Some(&said))?;
    // A session made for this attempt that was never given its prompt is not carried on.
    if fresh && !sent {
        let session = db.task(id)?.session;
        if !session.is_empty() {
            db.set_session(id, "")?;
        }
    }
    drop(claim);
    emit(&json!({ "ended": { "state": state, "how": how, "why": why } }));
    Ok(0)
}

fn begin(owner: &mut Owner, opening: &Opening, sent: &mut bool) -> std::result::Result<End, End> {
    let task = &opening.task;
    let (id, attempt) = (owner.claim.id, owner.claim.attempt);
    let fail = |owner: &mut Owner, why: String, how: &'static str| {
        owner.step_line(&format!("Interrupted: {why}"));
        End::Interrupted(why, how)
    };
    if !owner.until(INITIALIZED, |o| o.ready)? {
        return Err(fail(
            owner,
            "Grok's panel in this window did not start its server within 15 seconds, so nothing was sent"
                .to_owned(),
            "unready",
        ));
    }
    if task.session.is_empty() {
        let started = match owner.answer(
            "session/new",
            json!({ "cwd": opening.folder, "mcpServers": [] }),
        ) {
            Ok(started) => started,
            Err(Ok(why)) => return Err(fail(owner, why, "refused")),
            Err(Err(end)) => return Err(end),
        };
        let Some(session) = started["sessionId"]
            .as_str()
            .filter(|s| safe_session_id(s))
        else {
            return Err(fail(
                owner,
                "Grok did not name a valid session id when it started".to_owned(),
                "refused",
            ));
        };
        owner.session = session.to_owned();
        owner.seen = true;
    } else {
        if !safe_session_id(&task.session) {
            return Err(fail(
                owner,
                format!("Grok session id {:?} is not safe to resume", task.session),
                "refused",
            ));
        }
        owner.session = task.session.clone();
        if owner.relay_sessions.iter().any(|s| s == &owner.session) {
            owner.seen = true;
        } else {
            let session = owner.session.clone();
            if !owner.arm_resume(&session, Some(&opening.folder)) {
                return Err(fail(owner, "the relay has gone".to_owned(), "gone"));
            }
        }
    }
    let session = owner.session.clone();
    match owner.db.own_conversation(id, attempt, &session) {
        Ok(true) => {}
        Ok(false) => {
            return Err(fail(
                owner,
                format!("Grok's session {session} is another task's own, or this attempt is over"),
                "refused",
            ))
        }
        Err(error) => {
            return Err(fail(
                owner,
                format!("the board could not record the session: {error:#}"),
                "refused",
            ))
        }
    }
    if let Err(error) = owner.db.running(owner.claim, std::process::id(), false) {
        eprintln!("Task #{id}: could not record the session as running. {error:#}");
    }
    owner.emit(&json!({
        "open": {
            "session": session,
            "resume": !owner.seen,
        }
    }));
    if let Some(prompt) = &opening.prompt {
        if !owner.seen {
            let _ = owner.until(opened(), |o| o.seen || o.resume_failed.is_some())?;
            if let Some(why) = owner.resume_failed.take() {
                return Err(fail(owner, why, "refused"));
            }
            if !owner.seen {
                return Err(fail(owner, UNOPENED.to_owned(), "unopened"));
            }
        }
        let body = if task.session.is_empty() {
            format!("{}\n\n{prompt}", brief_note(owner.db, task))
        } else {
            prompt.clone()
        };
        owner.busy = true;
        owner.reply.clear();
        owner.announced = true;
        owner.event(json!({ "hook_event_name": "UserPromptSubmit", "prompt": prompt }));
        match owner.ask_prompt(&body, prompt) {
            Ok(req_id) => {
                *sent = true;
                owner.prompt_id = Some(req_id);
            }
            Err(why) => {
                owner.busy = false;
                owner.announced = false;
                owner.event(json!({ "hook_event_name": "Interrupt" }));
                return Err(fail(owner, format!("Could not send prompt: {why}"), "gone"));
            }
        }
    }
    let mut waits = opening.prompt.is_none() && !task.session.is_empty();
    loop {
        if waits && owner.seen {
            waits = false;
            owner.reopened();
        }
        if let Some(end) = owner.step(EVERY) {
            return Ok(end);
        }
    }
}

#[cfg(test)]
mod owner_tests {
    use super::*;
    use crate::board::Fields;
    use std::io::BufRead;

    struct PipeWriter(SyncSender<Vec<u8>>);
    impl Write for PipeWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .send(buf.to_vec())
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct ChanReader {
        rx: Receiver<Vec<u8>>,
        cur: Vec<u8>,
        pos: usize,
    }
    impl Read for ChanReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            while self.pos >= self.cur.len() {
                match self.rx.recv() {
                    Ok(chunk) => {
                        self.cur = chunk;
                        self.pos = 0;
                    }
                    Err(_) => return Ok(0),
                }
            }
            let n = buf.len().min(self.cur.len() - self.pos);
            buf[..n].copy_from_slice(&self.cur[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    struct MockRelay {
        link_recv: BufReader<Pipe>,
        link_send: Pipe,
    }

    fn mock_pair() -> (Link, MockRelay) {
        let tag = wire::secret().unwrap();
        #[cfg(windows)]
        let (listener, stream) = {
            let name = format!("entomatica-grok-test-{tag}");
            let listener = ListenerOptions::new()
                .name(name.as_str().to_ns_name::<GenericNamespaced>().unwrap())
                .create_sync()
                .unwrap();
            let client =
                Stream::connect(name.as_str().to_ns_name::<GenericNamespaced>().unwrap()).unwrap();
            (listener, client)
        };
        #[cfg(unix)]
        let (listener, stream) = {
            let sock = env::temp_dir().join(format!("entomatica-grok-test-{}.sock", &tag[..16]));
            let listener = ListenerOptions::new()
                .name(sock.as_path().to_fs_name::<GenericFilePath>().unwrap())
                .create_sync()
                .unwrap();
            let client =
                Stream::connect(sock.as_path().to_fs_name::<GenericFilePath>().unwrap()).unwrap();
            let _ = fs::remove_file(&sock);
            (listener, client)
        };
        let server_stream = listener.accept().unwrap();
        let owner_link = Link::new(stream);
        let mock_link = Link::new(server_stream);
        (
            owner_link,
            MockRelay {
                link_recv: mock_link.recv,
                link_send: mock_link.send,
            },
        )
    }

    fn recv_json(rx: &Receiver<Value>, what: &str) -> Value {
        rx.recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|e| panic!("timed out waiting for {what}: {e}"))
    }

    fn recv_until(rx: &Receiver<Value>, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let v = rx
                .recv_timeout(left)
                .unwrap_or_else(|e| panic!("timed out waiting for {what}: {e}"));
            if pred(&v) {
                return v;
            }
        }
    }

    fn spawn_json_reader(mut from: impl Read + Send + 'static) -> Receiver<Value> {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(&mut from);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                            if tx.send(v).is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        });
        rx
    }

    fn setup_board(prompt: &str, session: &str) -> (tempfile::TempDir, PathBuf, Board, u32, String) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home_dir = root.join("home");
        let project = root.join("repo");
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&project).unwrap();
        env::set_var("ENTOMATICA_HOME", &home_dir);
        Board::init(&project, 2).unwrap();
        let mut db = Board::open(&project).unwrap();
        let id = db
            .add(
                Some("Grok card"),
                true,
                false,
                &Fields {
                    provider: Some("grok".to_owned()),
                    place: Some("panel".to_owned()),
                    prompt: Some(prompt.to_owned()),
                    ..Fields::default()
                },
            )
            .unwrap();
        if !session.is_empty() {
            db.set_session(id, session).unwrap();
        }
        let key = wire::secret().unwrap();
        home::key_put(&key, &db, id).unwrap();
        db.issue(Some(id), &key).unwrap();
        (tmp, project, db, id, key)
    }

    #[test]
    fn owner_lifecycle_fresh_prompt_wait_stop_and_disconnect() {
        let _guard = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 1. Fresh session: session/new -> bind session -> prompt with quote -> user wait -> resolved -> stop/cancel -> review.
        {
            let (_tmp, project, mut db, id, key) = setup_board("Write tests", "");
            let (owner_link, mut mock) = mock_pair();
            let relay_rx = spawn_json_reader(mock.link_recv);
            let (win_tx, win_rx) = mpsc::sync_channel::<Vec<u8>>(32);
            let (out_tx, out_rx) = mpsc::sync_channel::<Vec<u8>>(64);
            let out_json = spawn_json_reader(ChanReader {
                rx: out_rx,
                cur: Vec::new(),
                pos: 0,
            });
            let win_in = ChanReader {
                rx: win_rx,
                cur: Vec::new(),
                pos: 0,
            };

            let handle = thread::spawn(move || {
                run_with_link(&mut db, id, 4242, &key, owner_link, win_in, PipeWriter(out_tx))
            });

            // Relay greeting triggers session/new.
            let ready = recv_until(&out_json, "owner ready", |v| v.get("ready").is_some());
            assert_eq!(ready["ready"]["task"], id);
            writeln!(mock.link_send, "{}", json!({ "relay": { "ready": true, "sessions": [] } })).unwrap();
            mock.link_send.flush().unwrap();

            let new_req = recv_json(&relay_rx, "session/new");
            assert_eq!(new_req["method"], "session/new");
            let new_id = new_req["id"].as_str().unwrap().to_owned();
            assert!(new_id.starts_with(MARK));
            writeln!(
                mock.link_send,
                "{}",
                json!({ "server": { "id": new_id, "result": { "sessionId": "grok-s1" } } })
            )
            .unwrap();
            mock.link_send.flush().unwrap();

            let open_msg = recv_until(&out_json, "owner open", |v| v.get("open").is_some());
            assert_eq!(open_msg["open"]["session"], "grok-s1");

            let prompt_req = recv_json(&relay_rx, "session/prompt");
            assert_eq!(prompt_req["method"], "session/prompt");
            assert_eq!(prompt_req["params"]["sessionId"], "grok-s1");
            assert_eq!(prompt_req["quote"], "Write tests");
            assert!(prompt_req["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Write tests"));
            let prompt_id = prompt_req["id"].as_str().unwrap().to_owned();
            writeln!(
                mock.link_send,
                "{}",
                json!({ "sent": { "id": prompt_id, "method": "session/prompt" } })
            )
            .unwrap();
            // Stream chunk + user-wait approval request.
            writeln!(
                mock.link_send,
                "{}",
                json!({
                    "server": {
                        "method": "session/update",
                        "params": {
                            "sessionId": "grok-s1",
                            "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Working on it." } }
                        }
                    }
                })
            )
            .unwrap();
            writeln!(
                mock.link_send,
                "{}",
                json!({
                    "server": {
                        "id": 77,
                        "method": "session/request_permission",
                        "params": { "sessionId": "grok-s1" }
                    }
                })
            )
            .unwrap();
            mock.link_send.flush().unwrap();

            // Wait until board records waiting ("asked").
            let mut check = Board::open(&project).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let t = check.task(id).unwrap();
                if t.session == "grok-s1" && t.attention == "asked" {
                    break;
                }
                assert!(Instant::now() < deadline, "card never entered asked state: {:?}", t.attention);
                thread::sleep(Duration::from_millis(25));
            }
            // Owner MUST NOT send any answer to request 77.
            assert!(relay_rx.recv_timeout(Duration::from_millis(100)).is_err());

            // User resolves approval in panel -> back to working.
            writeln!(
                mock.link_send,
                "{}",
                json!({ "extension": { "resolved": 77, "session": "grok-s1" } })
            )
            .unwrap();
            mock.link_send.flush().unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let t = check.task(id).unwrap();
                if t.attention == "working" {
                    break;
                }
                assert!(Instant::now() < deadline, "card never returned to working");
                thread::sleep(Duration::from_millis(25));
            }

            // Finish first turn.
            writeln!(
                mock.link_send,
                "{}",
                json!({ "server": { "id": prompt_id, "result": { "stopReason": "end_turn" } } })
            )
            .unwrap();
            mock.link_send.flush().unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let t = check.task(id).unwrap();
                if t.attention == "idle" {
                    break;
                }
                assert!(Instant::now() < deadline, "card never became idle after end_turn");
                thread::sleep(Duration::from_millis(25));
            }

            // Window send -> relay ack -> stop requested -> session/cancel -> stopped/review.
            win_tx
                .send(format!("{}\n", json!({ "send": "Second turn" })).into_bytes())
                .unwrap();
            let send2 = recv_json(&relay_rx, "second session/prompt");
            assert_eq!(send2["method"], "session/prompt");
            assert_eq!(send2["quote"], "Second turn");
            let send2_id = send2["id"].as_str().unwrap().to_owned();
            writeln!(
                mock.link_send,
                "{}",
                json!({ "sent": { "id": send2_id, "method": "session/prompt" } })
            )
            .unwrap();
            mock.link_send.flush().unwrap();
            let sent_ack = recv_until(&out_json, "window sent ack", |v| v.get("sent").is_some());
            assert_eq!(sent_ack["sent"]["session"], "grok-s1");

            check.conn().execute("UPDATE tasks SET stopped=1 WHERE id=?1", [id]).unwrap();
            let cancel = recv_json(&relay_rx, "session/cancel");
            assert_eq!(cancel["method"], "session/cancel");
            assert!(cancel.get("id").is_none());
            assert_eq!(cancel["params"]["sessionId"], "grok-s1");
            writeln!(
                mock.link_send,
                "{}",
                json!({ "server": { "id": send2_id, "result": { "stopReason": "cancelled" } } })
            )
            .unwrap();
            mock.link_send.flush().unwrap();

            let ended = recv_until(&out_json, "owner ended", |v| v.get("ended").is_some());
            assert_eq!(ended["ended"]["state"], "review");
            assert_eq!(ended["ended"]["how"], "stopped");
            assert_eq!(handle.join().unwrap().unwrap(), 0);
        }

        // 2. Clean disconnect while idle -> closed/review; resume arms `op: resume`.
        {
            let (_tmp, project, mut db, id, key) = setup_board("", "grok-existing");
            let (owner_link, mut mock) = mock_pair();
            let (_win_tx, win_rx) = mpsc::sync_channel::<Vec<u8>>(8);
            let (out_tx, out_rx) = mpsc::sync_channel::<Vec<u8>>(32);
            let out_json = spawn_json_reader(ChanReader {
                rx: out_rx,
                cur: Vec::new(),
                pos: 0,
            });
            let win_in = ChanReader {
                rx: win_rx,
                cur: Vec::new(),
                pos: 0,
            };
            let handle = thread::spawn(move || {
                run_with_link(&mut db, id, 4242, &key, owner_link, win_in, PipeWriter(out_tx))
            });
            recv_until(&out_json, "resume ready", |v| v.get("ready").is_some());
            writeln!(mock.link_send, "{}", json!({ "relay": { "ready": true, "sessions": [] } })).unwrap();
            mock.link_send.flush().unwrap();

            let mut line = String::new();
            mock.link_recv.read_line(&mut line).unwrap();
            let resume_msg: Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(resume_msg["op"], "resume");
            assert_eq!(resume_msg["sessionId"], "grok-existing");
            writeln!(
                mock.link_send,
                "{}",
                json!({ "resume": { "loaded": "grok-existing" } })
            )
            .unwrap();
            mock.link_send.flush().unwrap();
            recv_until(&out_json, "resume open", |v| v.get("open").is_some());
            // Opened again with nothing to say, it waits for the user.
            let mut board = Board::open(&project).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while board.task(id).unwrap().attention != "idle" {
                assert!(Instant::now() < deadline, "the reopened session never waited for the user");
                thread::sleep(Duration::from_millis(20));
            }

            drop(mock);
            let ended = recv_until(&out_json, "resume ended", |v| v.get("ended").is_some());
            assert_eq!(ended["ended"]["state"], "review");
            assert_eq!(ended["ended"]["how"], "gone");
            assert_eq!(handle.join().unwrap().unwrap(), 0);
            let final_task = Board::open(&project).unwrap().task(id).unwrap();
            assert_eq!(final_task.state, "review");
            assert_eq!(final_task.session, "grok-existing");
        }
    }
}
