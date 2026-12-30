//! `entomatica-grok`: JSON-RPC relay for Grok (`pawelhuryn.grok-vscode-phuryn`) and persistent
//! panel owner (`panel ID --window PID` for Grok tasks).
//!
//! Behaviour follows `wrapper/entomatical-grok.js`, `wrapper/relay-core.js`, and
//! `src/providerPanel.ts` (`r-spring/entomatical` `development/entomatica` at
//! `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee`, GNU GPL v3): transparent ACP stdio forwarding,
//! quoted board prompts, armed `session/new` -> `session/load` resume with quoted replay,
//! `session/cancel` stop, and strict request-only owner allowlist (never answering approvals,
//! questions, or plans). Changes: new Rust built on `relay::RelayHost` and `panel::RelayOwner`,
//! per-window endpoints under `ENTOMATICA_HOME`, FIFO bounded tracking, chained-relay `asked`
//! tracking, exact JSON id matching, and session-scoped response envelopes.
use crate::board::{Board, Task};
use crate::hooks::{self, Told};
use crate::panel::{
    adopt_task, brief_note, emit, emit_ready, existing_cwd, finalize_end, forward, opened_timeout,
    prepend_brief_preserving_slash, relay_prompt, request_id_key, spawn_panel_readers, stdout_out,
    validate_ticket, Out, PanelDriver, PanelEnd, RelayOwner, EVERY,
};
use crate::relay::{
    self, announced_in, connect_window, connect_window_pid, contains, contains_ascii_ci, find_program, match_notice,
    parsed, read_announcement_in, refuse, relay_main, write_to_ext, write_to_server, RelayCore,
    RelayDriver, ToExtension, ToServer, LOOKED,
};
use crate::session::checkout;
use crate::util::text::{json_str, json_str_any, quote_arg, truncate_chars};
use crate::{handoff, home, provider};
pub use crate::relay::RelayAnnouncement;
pub use crate::wire::{Link, Pipe};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{fs, thread};

pub const NAMES: &str = "grok-program";
pub const BEFORE: &str = "grok-panel-before.json";
pub const FOLDER: &str = "grok-relay";
pub const MARK: &str = "ento-";
pub const EXTENSION: &str = "pawelhuryn.grok-vscode-phuryn";
pub const SETTING_SECTION: &str = "grok";
pub const SETTING_KEY: &str = "cliPath";
pub const RUNS_IN: &str = "Grok's own panel, in the editor window whose Grok runs through entomatica-grok";
pub const MODE: &str = "Grok's panel runs with its own permissions and approvals. Approvals and questions are answered by you in the panel";
pub const ASKS: [&str; 4] = ["session/new", "session/load", "session/prompt", "session/cancel"];
pub const NO_RELAY: &str = "Grok's panel in this window does not run through entomatica-grok";
pub const UNOPENED: &str = "Grok's panel did not open the conversation within 30 seconds, so its prompt was not sent";
const UNOPENED_IDLE: &str = "Grok's panel did not open the conversation within 30 seconds";
pub const UNANSWERED: &str = "Grok did not confirm within 15 seconds that the turn was cancelled, so it may still be running in Grok's panel";

const RESERVED: &str = "ento-relay-";
const RESUME_WINDOW: Duration = Duration::from_secs(30);
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
const TRACKED_CAP: usize = 256;
const SESSIONS_CAP: usize = 64;
const REPLY_CAP: usize = 64 << 10;
/// Server notices forwarded to owners; first 3 are critical and bypass `LOOKED`.
const NOTICES: [&str; 13] = [
    "\"session/request_permission\"", "\"elicitation/create\"", "\"stopReason\"", "\"session/update\"",
    "ask_user_question", "exit_plan_mode", "ask_user", "ask_question", "exit_plan",
    "request_permission", "user_input", "request_approval", "mcp/elicit",
];
const USER_WAIT_HINTS: [&str; 8] = [
    "request_permission", "elicitation", "ask_user", "ask_question", "exit_plan", "user_input", "request_approval", "mcp/elicit",
];

fn say(text: &str) { crate::wrap::say("entomatica-grok", text); }

pub fn is_user_wait_method(method: &str) -> bool {
    const EXACT: [&str; 8] = [
        "session/request_permission", "elicitation/create", "x.ai/ask_user_question", "_x.ai/ask_user_question",
        "x.ai/exit_plan_mode", "_x.ai/exit_plan_mode", "x.ai/mcp/elicit", "_x.ai/mcp/elicit",
    ];
    const PARTS: [&str; 7] = ["ask_user", "ask_question", "exit_plan", "request_permission", "user_input", "request_approval", "mcp/elicit"];
    EXACT.iter().any(|m| method.eq_ignore_ascii_case(m)) || PARTS.iter().any(|p| contains_ascii_ci(method, p))
}

pub fn safe_session_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty() && b.len() <= 100 && id != "pending" && !id.starts_with("taken-") && !id.starts_with("failed-")
        && b[0].is_ascii_alphanumeric() && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(*c, b'.' | b'_' | b'-'))
}

pub fn quote_prompt(text: &str) -> String {
    text.split('\n').map(|l| format!("> {}", l.strip_suffix('\r').unwrap_or(l))).collect::<Vec<_>>().join("\n")
}

fn chunk(session: &str, text: String) -> Value {
    json!({
        "jsonrpc": "2.0", "method": "session/update",
        "params": { "sessionId": session, "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } } },
    })
}

pub fn board_prompt_chunk(session: &str, text: &str) -> Value {
    chunk(session, format!("\n\n> From the Entomatica board:\n{}\n\n", quote_prompt(text)))
}

pub fn quoted_replay(message: &Value, expected_session: &str) -> Option<Value> {
    if message["method"] != "session/update" || message["params"]["sessionId"].as_str() != Some(expected_session) { return None; }
    let u = &message["params"]["update"];
    if u["sessionUpdate"] != "user_message_chunk" || u["_meta"]["hideFromScrollback"] == true { return None; }
    Some(chunk(expected_session, format!("\n\n{}\n\n", quote_prompt(u["content"]["text"].as_str()?))))
}

pub fn prompt_shown(message: &Value) -> String {
    if let Some(q) = message["quote"].as_str() { return q.to_owned(); }
    message["params"]["prompt"].as_array().into_iter().flatten().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n")
}

pub fn validate_owner_request(message: &Value, ready: bool) -> std::result::Result<(), &'static str> {
    if !message.is_object() { return Err("A line that is not a JSON object"); }
    let method = message["method"].as_str().filter(|m| ASKS.contains(m));
    let id = message.get("id").filter(|v| !v.is_null());
    let marked = id.and_then(Value::as_str).is_some_and(|i| i.starts_with(MARK) && !i.starts_with(RESERVED) && i.len() <= 100);
    let notice = method == Some("session/cancel") && id.is_none();
    if method.is_none() || !(marked || notice) || message.get("result").is_some() || message.get("error").is_some() {
        return Err("Only session/new, session/load and session/prompt, each with an id that begins ento-, and the session/cancel notice may be asked");
    }
    if method == Some("session/prompt") && !message["params"]["sessionId"].as_str().is_some_and(safe_session_id) {
        return Err("A session/prompt must name the session it goes to");
    }
    if !ready { return Err("The extension's own initialize has not been answered yet"); }
    Ok(())
}

pub fn resume_op(message: &Value) -> std::result::Result<(String, Option<String>), &'static str> {
    let session = message["sessionId"].as_str().filter(|s| safe_session_id(s))
        .ok_or("A resume must name a session id of letters, digits, dot, dash and underscore")?;
    let cwd = match message.get("cwd") {
        None | Some(Value::Null) => None,
        Some(Value::String(c)) if Path::new(c).is_absolute() => Some(c.clone()),
        Some(_) => return Err("A resume's cwd must be a full path"),
    };
    Ok((session.to_owned(), cwd))
}

pub fn serving(args: &[OsString]) -> bool {
    let words: Vec<&str> = args.iter().map(|a| a.to_str().unwrap_or("")).collect();
    words.first().copied() == Some("agent") && !words[1..].iter().any(|w| matches!(*w, "--help" | "-h" | "help")) && words[1..].contains(&"stdio")
}

fn real_grok() -> std::result::Result<PathBuf, String> {
    let kept = home::dir().ok()
        .and_then(|d| fs::read_to_string(d.join(BEFORE)).ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["value"].as_str().map(|s| PathBuf::from(s.trim())))
        .filter(|k| !k.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.to_ascii_lowercase().starts_with("entomatica")));
    let me = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    let after = crate::provider::fallback_candidates("grok")
        .into_iter()
        .find(|p| crate::relay::is_other_exe(p, me.as_deref()));
    find_program("Grok", "grok", NAMES, None, |_| false, kept, after, "grok", say)
}

// ---------------------------------------------------------------------------
// Grok relay driver (`entomatica-grok`) built on `relay::RelayHost`
// ---------------------------------------------------------------------------

struct FifoMap<V> { map: HashMap<String, V>, order: VecDeque<String> }
impl<V> Default for FifoMap<V> { fn default() -> Self { Self { map: HashMap::new(), order: VecDeque::new() } } }
impl<V> FifoMap<V> {
    fn insert(&mut self, key: String, val: V, cap: usize) {
        if self.map.insert(key.clone(), val).is_none() {
            self.order.push_back(key);
            while self.order.len() > cap { if let Some(old) = self.order.pop_front() { self.map.remove(&old); } }
        }
    }
    fn remove(&mut self, key: &str) -> Option<V> {
        let v = self.map.remove(key)?;
        if let Some(i) = self.order.iter().position(|k| k == key) { self.order.remove(i); }
        Some(v)
    }
    fn contains_key(&self, key: &str) -> bool { self.map.contains_key(key) }
    fn is_empty(&self) -> bool { self.map.is_empty() }
}

#[derive(Default)]
struct GrokState {
    core: RelayCore, new_ids: FifoMap<()>, ext_prompts: FifoMap<String>, pending_user: FifoMap<String>,
    sessions: VecDeque<String>, active_session: Option<String>,
    resume: Option<(u64, String, Option<String>, Instant)>, held: Option<(Value, String, Instant)>,
    loads: u64,
}

impl GrokState {
    /// The id of the latest load this relay asked for. Each load has its own, so the late answer to
    /// one that timed out is never taken for the next one's.
    fn load_id(&self) -> String { format!("{RESERVED}load-{}", self.loads) }
    fn remember_session(&mut self, sid: &str) {
        if !safe_session_id(sid) || self.sessions.iter().any(|s| s == sid) { return; }
        if self.sessions.len() >= SESSIONS_CAP { self.sessions.pop_front(); }
        self.sessions.push_back(sid.to_owned());
    }
}

/// Match exact JSON `"id": <token>` values against tracked extension request ids so numeric id
/// `"1"` never false-matches digits in large payloads.
fn matches_tracked_id(s: &GrokState, line: &[u8]) -> bool {
    let mut i = 0;
    while let Some(off) = line.get(i..).and_then(|sl| sl.windows(4).position(|w| w == b"\"id\"")) {
        let mut p = i + off + 4;
        i = p;
        while p < line.len() && line[p].is_ascii_whitespace() { p += 1; }
        if line.get(p) != Some(&b':') { continue; }
        p += 1;
        while p < line.len() && line[p].is_ascii_whitespace() { p += 1; }
        let start = p;
        if line.get(p) == Some(&b'"') {
            p += 1;
            while p < line.len() {
                if line[p] == b'\\' { p = (p + 2).min(line.len()); continue; }
                let done = line[p] == b'"';
                p += 1;
                if done { break; }
            }
        } else {
            while p < line.len() && !matches!(line[p], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') { p += 1; }
        }
        if std::str::from_utf8(&line[start..p]).is_ok_and(|tok| s.new_ids.contains_key(tok) || s.ext_prompts.contains_key(tok)) {
            return true;
        }
    }
    false
}

fn expire_held(shared: &Arc<Mutex<GrokState>>, ext: &ToExtension) {
    let reply = {
        let Ok(mut s) = shared.lock() else { return };
        if !s.held.as_ref().is_some_and(|(_, _, at)| at.elapsed() >= LOAD_TIMEOUT) { return; }
        let Some((id, session, _)) = s.held.take() else { return };
        let error = json!({ "code": -32000, "message": "Timed out waiting for Grok to load the resumed session" });
        s.core.clients.broadcast(&json!({ "resume": { "failed": session, "error": error } }));
        json!({ "jsonrpc": "2.0", "id": id, "error": error })
    };
    write_to_ext(ext, format!("{reply}\n").as_bytes());
}

#[derive(Default)]
struct GrokRelay { state: Arc<Mutex<GrokState>> }

impl GrokRelay {
    fn take_resume(&self, ext: &ToExtension, id: &Value, params: &Value) -> Option<Value> {
        expire_held(&self.state, ext);
        let mut s = self.state.lock().ok()?;
        if s.held.is_some() { return None; }
        let (_, session, cwd, at) = s.resume.take()?;
        if at.elapsed() > RESUME_WINDOW { return None; }
        let cwd = cwd.map_or_else(|| params["cwd"].clone(), Value::String);
        let servers = params.get("mcpServers").cloned().unwrap_or_else(|| json!([]));
        s.loads += 1;
        let load = json!({ "jsonrpc": "2.0", "id": s.load_id(), "method": "session/load", "params": { "sessionId": session, "cwd": cwd, "mcpServers": servers } });
        s.held = Some((id.clone(), session, Instant::now()));
        drop(s);
        let (shared, ext) = (Arc::clone(&self.state), Arc::clone(ext));
        thread::spawn(move || { thread::sleep(LOAD_TIMEOUT); expire_held(&shared, &ext); });
        Some(load)
    }

    fn finish_resumed(&self, ext: &ToExtension, msg: &Value) -> bool {
        let reply = {
            let Ok(mut s) = self.state.lock() else { return true };
            if msg["id"] != s.load_id() { return true; }
            let Some((id, session, _)) = s.held.take() else { return true };
            let (reply, note) = match msg.get("error") {
                Some(e) => (json!({ "jsonrpc": "2.0", "id": id, "error": e }), json!({ "resume": { "failed": session, "error": e } })),
                None => {
                    let mut res = msg.get("result").filter(|r| r.is_object()).cloned().unwrap_or_else(|| json!({}));
                    res["sessionId"] = json!(session);
                    s.remember_session(&session);
                    s.active_session = Some(session.clone());
                    (json!({ "jsonrpc": "2.0", "id": id, "result": res }), json!({ "resume": { "loaded": session } }))
                }
            };
            s.core.clients.broadcast(&note);
            reply
        };
        write_to_ext(ext, format!("{reply}\n").as_bytes())
    }
}

impl RelayDriver for GrokRelay {
    const FOLDER: &'static str = FOLDER;
    const PIPE_PREFIX: &'static str = "entomatica-grok";
    const PANEL_NAME: &'static str = "Grok's panel";
    fn log(&self, msg: &str) { say(msg); }
    fn window_pid(&self) -> Option<u32> { relay::unwrap_window_pid(&["entomatical-grok"]) }
    fn connect_client(&self, tx: SyncSender<String>) -> Option<(u64, crate::relay::Behind)> {
        let mut s = self.state.lock().ok()?;
        let sessions: Vec<&str> = s.sessions.iter().map(String::as_str).collect();
        let greeting = json!({ "relay": { "ready": s.core.ready, "sessions": sessions, "active": s.active_session } });
        Some((s.core.clients.add(&greeting, tx), s.core.clients.behind.clone()))
    }
    fn disconnect_client(&self, id: u64) {
        if let Ok(mut s) = self.state.lock() {
            s.core.clients.remove(id);
            if s.resume.as_ref().is_some_and(|(owner_id, ..)| *owner_id == id) { s.resume = None; }
        }
    }

    fn on_extension_line(&self, line: &[u8], to: &ToServer, ext: &ToExtension) -> bool {
        let (ready, has_pending) = self.state.lock().map_or((true, false), |s| (s.core.ready, !s.pending_user.is_empty()));
        let initial = !ready && contains(line, "\"initialize\"");
        let msg = (initial || contains(line, "\"session/") || (has_pending && contains(line, "\"id\""))).then(|| parsed(line)).flatten();
        if let (true, Some(m)) = (initial, &msg) { if let Ok(mut s) = self.state.lock() { s.core.note_init(m); } }
        let load = msg.as_ref().filter(|m| m["method"] == "session/new")
            .and_then(|m| Some((m.get("id").filter(|v| !v.is_null())?, &m["params"])))
            .and_then(|(id, p)| self.take_resume(ext, id, p));
        let replaced;
        let out_bytes = match &load { Some(l) => { replaced = format!("{l}\n"); replaced.as_bytes() } None => line };
        let sent = write_to_server(to, out_bytes);
        if let (Some(m), Ok(mut s)) = (&msg, self.state.lock()) {
            if m.get("method").is_none() {
                if let Some(id) = m.get("id").filter(|v| !v.is_null()) {
                    if let Some(session) = s.pending_user.remove(&id.to_string()) {
                        s.core.clients.broadcast(&json!({ "extension": { "resolved": id, "session": session } }));
                    }
                }
            } else if let Some(method) = m["method"].as_str() {
                let sid = m["params"]["sessionId"].as_str().filter(|id| safe_session_id(id));
                if let Some(sid) = sid { s.remember_session(sid); }
                if method == "session/new" && load.is_none() {
                    s.active_session = None;
                    if let Some(id) = m.get("id").filter(|v| !v.is_null()) { s.new_ids.insert(id.to_string(), (), TRACKED_CAP); }
                    s.core.clients.broadcast(&json!({ "extension": { "method": method } }));
                } else if matches!(method, "session/load" | "session/resume" | "session/prompt" | "session/cancel") {
                    if matches!(method, "session/load" | "session/resume" | "session/prompt") {
                        if let Some(sid) = sid { s.active_session = Some(sid.to_owned()); }
                    }
                    if method == "session/prompt" {
                        if let (Some(id), Some(sid)) = (m.get("id").filter(|v| !v.is_null()), sid) {
                            s.ext_prompts.insert(id.to_string(), sid.to_owned(), TRACKED_CAP);
                        }
                    }
                    if let Some(sid) = sid { s.core.clients.broadcast(&json!({ "extension": { "method": method, "session": sid } })); }
                }
            }
        }
        sent
    }

    fn on_server_line(&self, line: &[u8], _to: &ToServer, ext: &ToExtension) -> bool {
        let (ready, owners, init, tracked_replies, loading, has_asked, expired, loads) = self.state.lock().map_or(
            (true, false, false, false, None, false, false, false),
            |s| (
                s.core.ready, !s.core.clients.is_empty(), s.core.init.is_some(),
                !s.new_ids.is_empty() || !s.ext_prompts.is_empty(),
                s.held.as_ref().map(|(_, sid, _)| sid.clone()), !s.core.asked.is_empty(),
                s.held.as_ref().is_some_and(|(_, _, at)| at.elapsed() >= LOAD_TIMEOUT), s.loads > 0,
            ),
        );
        if expired { expire_held(&self.state, ext); }
        let ours = (has_asked || loads) && contains(line, relay::MARK_QUOTED);
        let answer = !ready && init && contains(line, "\"result\"");
        let tracked = tracked_replies && (contains(line, "\"result\"") || contains(line, "\"error\""))
            && (if line.len() <= LOOKED { contains(line, "\"id\"") } else { self.state.lock().is_ok_and(|s| matches_tracked_id(&s, line)) });
        let maybe_user_req = contains(line, "\"method\"") && contains(line, "\"id\"")
            && (line.len() <= LOOKED || USER_WAIT_HINTS.iter().any(|h| contains(line, h)));
        let wanted = owners && match_notice(line, &NOTICES, 3, say);
        let replay = loading.is_some() && line.len() <= LOOKED && contains(line, "\"user_message_chunk\"");
        let Some(msg) = (ours || answer || tracked || maybe_user_req || wanted || replay).then(|| parsed(line)).flatten() else {
            return write_to_ext(ext, line);
        };
        let response = msg.get("method").is_none();
        if ours && response {
            if msg["id"].as_str().is_some_and(|i| i.starts_with(RESERVED)) { return self.finish_resumed(ext, &msg); }
            if let Ok(mut s) = self.state.lock() {
                if s.core.take_asked(&msg) { s.core.clients.broadcast(&json!({ "server": msg })); return true; }
            }
        }
        let went = match loading.as_deref().filter(|_| replay).and_then(|sid| quoted_replay(&msg, sid)) {
            Some(quoted) => write_to_ext(ext, format!("{quoted}\n").as_bytes()),
            None => write_to_ext(ext, line),
        };
        if let Ok(mut s) = self.state.lock() {
            let (mut notify, mut resolved_session) = (wanted, None::<String>);
            if let (Some(method), Some(id)) = (msg["method"].as_str(), msg.get("id").filter(|v| !v.is_null())) {
                if is_user_wait_method(method) {
                    let explicit_sid = msg["params"]["sessionId"].as_str().filter(|id| safe_session_id(id));
                    if explicit_sid.is_none() && s.sessions.len() > 1 {
                        notify = false;
                    } else {
                        let sid = explicit_sid
                            .or_else(|| (s.sessions.len() == 1).then(|| s.sessions[0].as_str()))
                            .unwrap_or_default()
                            .to_owned();
                        s.pending_user.insert(id.to_string(), sid.clone(), TRACKED_CAP);
                        if !sid.is_empty() && explicit_sid.is_none() { resolved_session = Some(sid); }
                        notify = true;
                    }
                }
            }
            if response {
                if let Some(id) = msg.get("id").filter(|v| !v.is_null()) {
                    let key = id.to_string();
                    if s.new_ids.remove(&key).is_some() {
                        if let Some(sid) = msg["result"]["sessionId"].as_str() {
                            s.remember_session(sid);
                            s.active_session = Some(sid.to_owned());
                        }
                        notify = true;
                    }
                    if let Some(sid) = s.ext_prompts.remove(&key) { resolved_session = Some(sid); notify = true; }
                }
            }
            if notify {
                let env = resolved_session.map_or_else(|| json!({ "server": msg }), |sid| json!({ "server": msg, "session": sid }));
                s.core.clients.broadcast(&env);
            }
            if answer && response { s.core.check_ready(&msg); }
        }
        went
    }

    fn on_owner_message(&self, client: u64, mut msg: Value, reply: &SyncSender<String>, to: &ToServer, ext: &ToExtension) {
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        if msg.get("op").is_some() {
            return match (msg["op"].as_str(), resume_op(&msg)) {
                (Some("resume"), Ok((session, cwd))) => {
                    expire_held(&self.state, ext);
                    if let Ok(mut s) = self.state.lock() {
                        if !s.core.ready {
                            refuse(reply, &id, "The extension's own initialize has not been answered yet");
                            return;
                        }
                        if s.held.is_some()
                            || s.resume.as_ref().is_some_and(|(_, existing, _, at)| existing != &session && at.elapsed() <= RESUME_WINDOW)
                        {
                            refuse(reply, &id, "Another Grok session resume is already pending in this window");
                            return;
                        }
                        s.resume = Some((client, session.clone(), cwd, Instant::now()));
                        let _ = reply.try_send(format!("{}\n", json!({ "armed": { "sessionId": session } })));
                    }
                }
                (Some("resume"), Err(why)) => refuse(reply, &id, why),
                _ => refuse(reply, &id, "The only op is resume"),
            };
        }
        let ready = self.state.lock().map(|s| s.core.ready).unwrap_or(false);
        if let Err(why) = validate_owner_request(&msg, ready) { return refuse(reply, &id, why); }
        let shown = (msg["method"] == "session/prompt")
            .then(|| board_prompt_chunk(msg["params"]["sessionId"].as_str().unwrap_or_default(), &prompt_shown(&msg)));
        if let Some(fields) = msg.as_object_mut() { fields.remove("quote"); }
        msg["jsonrpc"] = json!("2.0");
        if let (Some(id_str), Ok(mut s)) = (id.as_str(), self.state.lock()) { s.core.insert_asked(id_str.to_owned()); }
        if write_to_server(to, format!("{msg}\n").as_bytes()) {
            if let Some(shown) = shown { write_to_ext(ext, format!("{shown}\n").as_bytes()); }
            let _ = reply.try_send(format!("{}\n", json!({ "sent": { "id": id, "method": msg["method"] } })));
        } else {
            if let (Some(id_str), Ok(mut s)) = (id.as_str(), self.state.lock()) { s.core.remove_asked(id_str); }
            refuse(reply, &id, "The server has gone");
        }
    }
}

pub fn grok() -> ExitCode { relay_main(real_grok, serving, GrokRelay::default, say) }
pub fn announced(window: u32) -> Result<PathBuf> { announced_in(FOLDER, window) }
pub fn read_announcement(window: u32) -> Result<RelayAnnouncement> { read_announcement_in(FOLDER, window) }
pub fn connect(window: u32) -> Result<Link> { connect_window(FOLDER, window, None) }
pub fn connect_pid(window: u32) -> Result<(Link, u32)> { connect_window_pid(FOLDER, window, None) }
pub fn connect_with_token(window: u32, token: &str) -> Result<Link> { connect_window(FOLDER, window, Some(token)) }

// ---------------------------------------------------------------------------
// Persistent Grok panel owner (`panel ID --window PID`) built on `panel::RelayOwner`
// ---------------------------------------------------------------------------

const WAIT_PROMPT_MAX: usize = 360;

fn wait_line(method: &str) -> &'static str {
    if contains_ascii_ci(method, "exit_plan") { "Has a plan for you to approve in Grok's panel" }
    else if contains_ascii_ci(method, "ask_user") || contains_ascii_ci(method, "ask_question") || contains_ascii_ci(method, "user_input") {
        "Asked you something in Grok's panel"
    } else { "Waiting for your approval in Grok's panel" }
}

fn inline_clean(s: &str) -> String { s.split_whitespace().collect::<Vec<_>>().join(" ") }

fn clip_wait_prompt(raw: &str) -> Option<String> {
    let clean = inline_clean(&handoff::redact(raw));
    if clean.is_empty() { return None; }
    Some(if clean.chars().count() <= WAIT_PROMPT_MAX { clean } else { truncate_chars(&clean, WAIT_PROMPT_MAX - 1, "…") })
}

fn format_command(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let clean = inline_clean(s);
            (!clean.is_empty()).then_some(clean)
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(Value::as_str).map(|a| {
                let t = a.trim();
                if t.is_empty() || t.chars().any(char::is_whitespace) { quote_arg(t) } else { t.to_owned() }
            }).collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        _ => None,
    }
}

fn option_labels(v: Option<&Value>) -> Vec<String> {
    let Some(items) = v.and_then(Value::as_array) else { return Vec::new() };
    let mut out = Vec::new();
    for item in items {
        let label = item.as_str().map(inline_clean)
            .or_else(|| json_str_any(item, &["label", "name", "title", "value"]).map(inline_clean))
            .filter(|s| !s.is_empty());
        if let Some(l) = label { out.push(l); }
    }
    if out.len() > 6 {
        let extra = out.len() - 5;
        out.truncate(5);
        out.push(format!("+{extra} more"));
    }
    out
}

fn append_options(base: String, opts: &[String]) -> String {
    if opts.is_empty() { base } else { format!("{base} (Options: {})", opts.join(", ")) }
}

fn format_questions(params: &Value) -> Option<String> {
    let qs = params.get("questions").and_then(Value::as_array)?;
    let mut parts = Vec::new();
    for q in qs {
        let text = json_str_any(q, &["question", "prompt", "message", "header", "title"]).map(inline_clean).unwrap_or_default();
        let opts = option_labels(q.get("options").or_else(|| q.get("choices")));
        if !text.is_empty() { parts.push(append_options(text, &opts)); }
        else if !opts.is_empty() { parts.push(format!("Options: {}", opts.join(", "))); }
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

fn tool_input_detail(raw: &Value) -> Option<String> {
    let parsed_owned = raw.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok());
    let obj = parsed_owned.as_ref().unwrap_or(raw);
    if let Some(cmd) = obj.get("command").and_then(format_command) { return Some(cmd); }
    if let Some(s) = json_str_any(obj, &["file_path", "path", "url", "query", "description", "reason", "prompt", "message"]) {
        return Some(inline_clean(s));
    }
    raw.as_str().map(inline_clean).filter(|s| !s.is_empty())
}

fn tool_call_content_text(tc: &Value) -> Option<String> {
    let items = tc.get("content").and_then(Value::as_array)?;
    for item in items {
        if let Some(t) = item.pointer("/content/text").and_then(Value::as_str).or_else(|| item.get("text").and_then(Value::as_str)) {
            let clean = inline_clean(t);
            if !clean.is_empty() { return Some(clean); }
        }
    }
    None
}

fn grok_wait_prompt(method: &str, params: &Value) -> Option<String> {
    if let Some(qs) = format_questions(params) { return clip_wait_prompt(&qs); }
    if contains_ascii_ci(method, "exit_plan") {
        let plan = json_str_any(params, &["planContent", "plan_content", "plan", "message", "description", "prompt", "title"])?;
        let summary: Vec<String> = plan.lines()
            .map(|l| inline_clean(l.trim().trim_start_matches('#')))
            .filter(|l| !l.is_empty())
            .take(4)
            .collect();
        if summary.is_empty() { return None; }
        return clip_wait_prompt(&format!("Approve plan: {}", summary.join(" — ")));
    }
    if contains_ascii_ci(method, "elicit") {
        let server = json_str_any(params, &["serverName", "server_name", "server"]).map(inline_clean);
        let msg = json_str_any(params, &["message", "prompt", "description", "question"]).map(inline_clean);
        let url = json_str(params, "url").map(inline_clean);
        let mut body = match (server, msg) {
            (Some(s), Some(m)) => if contains_ascii_ci(&m, &s) { m } else { format!("{s}: {m}") },
            (None, Some(m)) => m,
            (Some(s), None) => if let Some(u) = &url { format!("{s}: {u}") } else { format!("MCP request from {s}") },
            (None, None) => url.clone()?,
        };
        if let Some(u) = url.filter(|u| !body.contains(u.as_str())) { body.push_str(&format!(" ({u})")); }
        return clip_wait_prompt(&body);
    }
    let tc = params.get("toolCall").or_else(|| params.get("tool_call"));
    let title = tc.and_then(|t| json_str_any(t, &["title", "description"])).map(inline_clean);
    let tool = tc.and_then(|t| json_str_any(t, &["toolName", "tool_name", "name", "kind"]))
        .or_else(|| json_str_any(params, &["toolName", "tool_name", "tool"]))
        .map(inline_clean);
    let detail = tc.and_then(|t| t.get("rawInput").or_else(|| t.get("raw_input")).or_else(|| t.get("input")).or_else(|| t.get("arguments")).and_then(tool_input_detail))
        .or_else(|| params.get("command").and_then(format_command))
        .or_else(|| tc.and_then(|t| t.get("locations").and_then(Value::as_array)?.iter().find_map(|l| json_str(l, "path").map(inline_clean))))
        .or_else(|| tc.and_then(tool_call_content_text));
    let reason = json_str_any(params, &["question", "message", "prompt", "reason", "description", "title"]).map(inline_clean);
    let opts = option_labels(params.get("options").or_else(|| params.get("choices")));
    let mut base = match (title, tool.as_deref(), detail) {
        (Some(ti), _, Some(d)) if !contains_ascii_ci(&ti, &d) => format!("{ti}: {d}"),
        (Some(ti), _, _) => ti,
        (None, Some(tl), Some(d)) if !contains_ascii_ci(&d, tl) => format!("{tl}: {d}"),
        (None, _, Some(d)) => d,
        (None, Some(tl), None) => match reason.as_deref() {
            Some(r) if !contains_ascii_ci(r, tl) => format!("{tl}: {r}"),
            Some(r) => r.to_owned(),
            None => tl.to_owned(),
        },
        (None, None, None) => reason.clone().unwrap_or_default(),
    };
    if let Some(r) = reason.as_deref() {
        if !base.is_empty() && !contains_ascii_ci(&base, r) { base.push_str(&format!(" — {r}")); }
    }
    if base.is_empty() {
        if opts.is_empty() { return None; }
        return clip_wait_prompt(&format!("Options: {}", opts.join(", ")));
    }
    let is_approval = contains_ascii_ci(method, "permission") || contains_ascii_ci(method, "approval");
    let prefixed = if is_approval && !base.to_ascii_lowercase().starts_with("approve") { format!("Approve: {base}") } else { base };
    clip_wait_prompt(&append_options(prefixed, &opts))
}

fn append_reply(buf: &mut String, chunk: &str) {
    buf.push_str(chunk);
    if buf.len() > REPLY_CAP {
        let mut drop_at = buf.len() - REPLY_CAP;
        while drop_at < buf.len() && !buf.is_char_boundary(drop_at) { drop_at += 1; }
        buf.drain(..drop_at);
    }
}

#[derive(Default)]
struct GrokDriver {
    relay_sessions: Vec<String>, active_session: Option<String>, has_active_field: bool,
    session: String, folder: String, spoken: bool, resume_failed: Option<String>,
    prompt_id: Option<String>, pending_send: Option<String>, last_title: Option<String>,
}
type Owner<'a> = RelayOwner<'a, GrokDriver>;

impl GrokDriver {
    fn ask_prompt(owner: &mut Owner<'_>, body: &str, quote: &str) -> std::result::Result<String, &'static str> {
        let id = owner.next_id();
        let msg = json!({ "id": id, "method": "session/prompt", "quote": quote, "params": { "sessionId": owner.driver.session, "prompt": [{ "type": "text", "text": body }] } });
        if !owner.send_line(&msg) { return Err("the relay has gone"); }
        owner.asked.insert(id.clone(), "prompt");
        Ok(id)
    }

    fn arm_resume(owner: &mut Owner<'_>, session: &str, cwd: Option<&str>) -> bool {
        let mut msg = json!({ "op": "resume", "sessionId": session });
        if let Some(dir) = cwd { msg["cwd"] = json!(dir); }
        owner.send_line(&msg)
    }

    fn apply_title(owner: &mut Owner<'_>, raw: &str) {
        let Some(title) = hooks::fitting(raw) else { return };
        if owner.driver.last_title.as_deref() == Some(title.as_str()) { return; }
        if owner.db.named(owner.claim.id).unwrap_or(true) { return; }
        owner.driver.last_title = Some(title.clone());
        owner.record(&Told { title: Some(title), ..Told::default() });
    }

    fn record_transcript_path(owner: &Owner<'_>) {
        let id = owner.claim.id;
        if owner.db.fact(id, "transcript.path").ok().flatten().is_some_and(|s| !s.trim().is_empty()) {
            return;
        }
        if let Some((_, path)) = crate::agents::locate_transcript(owner.db, id) {
            let _ = owner.db.set_fact(id, "transcript.path", &path.to_string_lossy());
        }
    }

    fn sync_summary_title(owner: &mut Owner<'_>) {
        if owner.driver.session.is_empty() || owner.db.named(owner.claim.id).unwrap_or(true) { return; }
        let (session, folder) = (owner.driver.session.clone(), owner.driver.folder.clone());
        if let Some(title) = hooks::grok_title(&session, &folder, "") {
            Self::apply_title(owner, &title);
        }
    }

    fn finish_turn(owner: &mut Owner<'_>, answer: std::result::Result<Value, String>) -> Option<PanelEnd> {
        owner.busy = false; owner.driver.prompt_id = None; owner.driver.pending_send = None;
        owner.questions.clear(); owner.announced = false;
        let reply = std::mem::take(&mut owner.reply);
        match answer {
            Ok(res) => match res["stopReason"].as_str().unwrap_or("end_turn") {
                "cancelled" => owner.event(json!({ "hook_event_name": "Interrupt" })),
                "refusal" => owner.event(json!({ "hook_event_name": "StopFailure", "error": "Grok refused the turn", "last_assistant_message": reply })),
                _ => owner.event(json!({ "hook_event_name": "Stop", "last_assistant_message": reply })),
            },
            Err(error) if owner.interrupting.is_none() => owner.event(json!({ "hook_event_name": "StopFailure", "error": error, "last_assistant_message": reply })),
            Err(_) => {}
        }
        Self::sync_summary_title(owner);
        Self::record_transcript_path(owner);
        owner.interrupting.is_some().then(|| owner.stop_immediate("you asked with entomatica stop, and Grok cancelled the turn"))
    }

    fn answered(owner: &mut Owner<'_>, id: &str, answer: std::result::Result<Value, String>) -> Option<PanelEnd> {
        match owner.asked.remove(id)? {
            "prompt" => {
                if owner.driver.pending_send.take_if(|sent| sent == id).is_some() {
                    match &answer {
                        // An answer can overtake the relay's word that it sent the line. It proves the same.
                        Ok(_) => owner.emit(&json!({ "sent": { "session": owner.driver.session, "id": id } })),
                        Err(why) => owner.emit(&json!({ "error": format!("Grok did not take the line: {why}") })),
                    }
                }
                Self::finish_turn(owner, answer)
            }
            _ => { owner.answers.insert(id.to_owned(), answer); None }
        }
    }
}

impl PanelDriver for GrokDriver {
    const PROVIDER: &'static str = "grok";
    const DISPLAY_NAME: &'static str = "Grok";
    const PANEL_NAME: &'static str = "Grok's panel";
    const SERVER_LABEL: &'static str = "Grok's server";
    const UNANSWERED: &'static str = UNANSWERED;
    const GONE_DEFAULT: &'static str = "Grok's panel no longer has the conversation";

    fn has_inflight(owner: &Owner<'_>) -> bool { owner.driver.prompt_id.is_some() }

    fn on_stop(owner: &mut Owner<'_>) -> Option<PanelEnd> {
        if owner.busy && !owner.driver.session.is_empty() {
            let cancel = json!({ "method": "session/cancel", "params": { "sessionId": owner.driver.session } });
            if !owner.send_line(&cancel) { return Some(owner.gone(false)); }
            owner.interrupting = Some(Instant::now());
            return None;
        }
        Some(owner.stop_immediate(if owner.busy {
            "you asked with entomatica stop. Grok had not named the session yet, so nothing could be cancelled: stop it in Grok's panel"
        } else {
            "you asked with entomatica stop. No turn was running, so nothing was interrupted"
        }))
    }

    fn on_window_send(owner: &mut Owner<'_>, text: &str) -> Option<PanelEnd> {
        if !owner.check_can_send(!owner.driver.session.is_empty(), owner.driver.prompt_id.is_some()) { return None; }
        let id = match Self::ask_prompt(owner, text, text) {
            Ok(id) => id, Err(why) => { owner.emit(&json!({ "error": format!("Nothing was sent: {why}") })); return None; }
        };
        owner.driver.prompt_id = Some(id.clone()); owner.driver.pending_send = Some(id);
        owner.driver.spoken = true;
        owner.busy = true; owner.reply.clear(); owner.announced = true;
        owner.event(json!({ "hook_event_name": "UserPromptSubmit", "prompt": text }));
        None
    }

    fn on_window_other(owner: &mut Owner<'_>, said: &Value) -> Option<PanelEnd> {
        if said.get("op").and_then(Value::as_str) == Some("resume") || said.get("resume").is_some() {
            let candidate = if said.get("op").and_then(Value::as_str) == Some("resume") {
                said.get("sessionId").and_then(Value::as_str)
            } else {
                said["resume"].as_str().or_else(|| (said["resume"] == true && !owner.driver.session.is_empty()).then_some(owner.driver.session.as_str()))
            };
            let Some(target) = candidate else { owner.emit(&json!({ "error": "A resume must name a session id" })); return None; };
            let mut probe = json!({ "op": "resume", "sessionId": target });
            if let Some(cwd) = said.get("cwd") { probe["cwd"] = cwd.clone(); }
            let (target, cwd) = match resume_op(&probe) { Ok(p) => p, Err(w) => { owner.emit(&json!({ "error": w })); return None; } };
            if !owner.driver.session.is_empty() && target != owner.driver.session {
                owner.emit(&json!({ "error": "This task already owns another Grok session" }));
            } else if !Self::arm_resume(owner, &target, cwd.as_deref()) {
                owner.emit(&json!({ "error": "Could not arm resume: the relay has gone" }));
            }
            return None;
        }
        owner.emit(&json!({ "error": "A line sends a prompt, resumes a session, or ends the attempt" }));
        None
    }

    fn on_relay_hello(owner: &mut Owner<'_>, relay: &Value) {
        owner.driver.has_active_field = relay.get("active").is_some();
        owner.driver.active_session = relay["active"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        if let Some(sessions) = relay["sessions"].as_array() {
            owner.driver.relay_sessions = sessions.iter().filter_map(Value::as_str).map(str::to_owned).collect();
        }
        if !owner.driver.session.is_empty() {
            let already_active = if owner.driver.has_active_field {
                owner.driver.active_session.as_deref() == Some(owner.driver.session.as_str())
            } else {
                owner.driver.relay_sessions.iter().any(|s| s == &owner.driver.session)
            };
            if already_active { owner.seen = true; }
        }
    }

    fn on_other_relay(owner: &mut Owner<'_>, msg: &Value) -> Option<PanelEnd> {
        if let Some(id) = msg["sent"]["id"].as_str().filter(|id| owner.driver.pending_send.as_deref() == Some(*id)) {
            owner.driver.pending_send = None;
            owner.emit(&json!({ "sent": { "session": owner.driver.session, "id": id } }));
        } else if let Some(resume) = msg.get("resume") {
            if resume["loaded"].as_str().is_some_and(|s| !owner.driver.session.is_empty() && s == owner.driver.session) {
                owner.seen = true; owner.driver.resume_failed = None;
            } else if resume["failed"].as_str().is_some_and(|s| !owner.driver.session.is_empty() && s == owner.driver.session) {
                owner.driver.resume_failed = Some(resume["error"]["message"].as_str().unwrap_or("Grok could not load the resumed session").to_owned());
            }
        }
        None
    }

    fn on_extension(owner: &mut Owner<'_>, ext: &Value) -> Option<PanelEnd> {
        if let Some(resolved) = ext.get("resolved") {
            let sid = ext["session"].as_str().unwrap_or_default();
            if (sid.is_empty() || owner.driver.session.is_empty() || sid == owner.driver.session)
                && request_id_key(resolved).is_some_and(|k| owner.questions.remove(&k)) && owner.questions.is_empty()
            {
                if owner.busy { owner.working(); } else { owner.idle_ready(); }
            }
        } else if let Some(method) = ext["method"].as_str() {
            if let Some(sid) = ext["session"].as_str().filter(|s| !s.is_empty()) {
                if !owner.driver.relay_sessions.iter().any(|s| s == sid) && owner.driver.relay_sessions.len() < SESSIONS_CAP {
                    owner.driver.relay_sessions.push(sid.to_owned());
                }
            }
            if !owner.driver.session.is_empty() && ext["session"].as_str() == Some(owner.driver.session.as_str()) {
                owner.seen = true;
                if method == "session/prompt" {
                    owner.driver.spoken = true;
                    if !owner.busy {
                        owner.busy = true; owner.reply.clear();
                        if !std::mem::take(&mut owner.announced) { owner.working(); }
                    }
                }
            }
        }
        None
    }

    fn on_refused(owner: &mut Owner<'_>, id: &str, why: String) -> Option<PanelEnd> {
        if id.is_empty() && owner.interrupting.is_some() {
            owner.interrupting = None;
            let msg = format!("Grok did not cancel the turn: {why}");
            owner.step_line(&msg);
            return Some(PanelEnd::Stopped(msg, "stopped"));
        }
        if id.is_empty() && !owner.seen { owner.driver.resume_failed = Some(why); return None; }
        Self::answered(owner, id, Err(why))
    }

    fn on_response(owner: &mut Owner<'_>, id: &str, ans: std::result::Result<Value, String>, env: &Value) -> Option<PanelEnd> {
        if owner.asked.contains_key(id) { return Self::answered(owner, id, ans); }
        // The relay names the session of each turn the panel started. An answer without one belongs
        // to another task's own prompt, or to no turn at all.
        let same = env["session"].as_str() == Some(owner.driver.session.as_str());
        let server = &env["server"];
        if owner.busy && !owner.driver.session.is_empty() && same
            && (server["result"]["stopReason"].is_string() || (server.get("error").is_some() && owner.driver.prompt_id.is_none()))
        {
            owner.driver.spoken = true;
            return Self::finish_turn(owner, ans);
        }
        None
    }

    fn on_server_event(owner: &mut Owner<'_>, method: &str, params: &Value, ask_id: Option<&Value>, _server: &Value) -> Option<PanelEnd> {
        let event_session = params["sessionId"].as_str().filter(|s| !s.is_empty());
        if let Some(id) = ask_id {
            let mine = !owner.driver.session.is_empty()
                && (event_session == Some(owner.driver.session.as_str())
                    || (event_session.is_none() && owner.driver.relay_sessions.len() <= 1 && owner.busy));
            if is_user_wait_method(method) && mine && request_id_key(id).is_some_and(|k| owner.questions.insert(k)) {
                let extracted = grok_wait_prompt(method, params);
                let line = extracted.as_deref().unwrap_or_else(|| wait_line(method));
                let said = extracted.as_deref().unwrap_or("");
                let _ = owner.db.set_fact(owner.claim.id, "said", &json!({ "attempt": owner.claim.attempt, "text": said }).to_string());
                owner.waiting(method, line);
            }
        } else if method == "session/update" && !owner.driver.session.is_empty() && event_session == Some(owner.driver.session.as_str()) {
            let u = &params["update"];
            if u["sessionUpdate"] == "session_info_update" {
                if let Some(t) = u["title"].as_str()
                    .or_else(|| u["generated_title"].as_str())
                    .or_else(|| u["session_summary"].as_str())
                {
                    Self::apply_title(owner, t);
                }
            } else if owner.busy {
                owner.driver.spoken = true;
                if u["sessionUpdate"] == "agent_message_chunk" && u["content"]["type"].as_str().unwrap_or("text") == "text" {
                    if let Some(t) = u["content"]["text"].as_str() { append_reply(&mut owner.reply, t); }
                }
            }
        }
        None
    }
}

struct Opening { task: Task, folder: String, prompt: Option<String> }

pub(crate) fn run(db: &mut Board, id: u32, window: u32) -> Result<u8> {
    let (_, key) = validate_ticket(db, id, "grok", |task| {
        ensure!(task.provider == "grok", "Task #{id} runs on {}, not on Grok", if task.provider.is_empty() { "no provider" } else { task.provider.as_str() });
        // The extension draws only the sessions it opened itself, and has no command that opens one
        // by id: a new conversation would run where nobody sees it or can answer its questions.
        ensure!(!task.session.is_empty(), "Grok's panel cannot show a conversation that the board starts, so nothing was started. Open task #{id} in a terminal instead:  entomatica edit {id} --place held");
        provider::one_sign_in(&task.provider, &task.place, &task.account)
    })?;
    let (link, server_pid) = connect_pid(window).map_err(|why| anyhow::anyhow!(
        "{NO_RELAY} ({why:#}). Connect Grok's panel to Entomatica, restart Grok so that it starts again through entomatica-grok, then open task #{id} again. If no editor opens it within two minutes, it returns to Queued"
    ))?;
    run_with_link_pid(db, id, window, &key, link, server_pid, io::stdin(), stdout_out())
}

pub fn run_attach(db: &mut Board, id: u32, window: u32) -> Result<u8> {
    home::require(db)?;
    let (link, server_pid) = connect_pid(window).map_err(|why| anyhow::anyhow!(
        "{NO_RELAY} ({why:#}). Connect Grok's panel to Entomatica and restart Grok so it runs through entomatica-grok"
    ))?;
    let (claim, _same_attempt) = db.attach_panel(id, "grok")?;
    let _ = db.listens(&claim, "grok");
    let mut task = db.task(id)?;
    task.attempt = claim.attempt;
    let folder = forward(&existing_cwd(db, &task));
    let opening = Opening { prompt: None, task, folder };
    let out = stdout_out();
    emit_ready(&out, &claim, &opening.task, &opening.folder, &forward(&db.project), "", &opening.task.model, MODE, Some(window));
    let (send, heard) = spawn_panel_readers(link, io::stdin(), out.clone());
    let end = {
        let driver = GrokDriver { folder: opening.folder.clone(), ..GrokDriver::default() };
        let mut owner = RelayOwner::new(db, &claim, send, out.clone(), heard, driver).with_server_pid(server_pid);
        begin(&mut owner, &opening, &mut false).unwrap_or_else(|e| e)
    };
    emit(&out, &finalize_end(db, claim, end, "Grok's panel", false)?);
    Ok(0)
}

#[cfg(test)]
fn run_with_link(db: &mut Board, id: u32, window: u32, key: &str, link: Link, input: impl Read + Send + 'static, out: Out) -> Result<u8> {
    run_with_link_pid(db, id, window, key, link, std::process::id(), input, out)
}

#[allow(clippy::too_many_arguments)]
fn run_with_link_pid(db: &mut Board, id: u32, window: u32, key: &str, link: Link, server_pid: u32, input: impl Read + Send + 'static, out: Out) -> Result<u8> {
    let (claim, opening) = adopt_task(db, id, key, "grok", |db, claim| {
        let (mut task, folder) = (db.task(id)?, forward(&checkout(&db.project, claim)?));
        task.attempt = claim.attempt;
        Ok(Opening { prompt: relay_prompt(db, id, claim.attempt, &task.session)?, task, folder })
    })?;
    emit_ready(&out, &claim, &opening.task, &opening.folder, &forward(&db.project), opening.prompt.as_deref().unwrap_or(""), &opening.task.model, MODE, Some(window));
    let (send, heard) = spawn_panel_readers(link, input, out.clone());
    let (fresh, mut sent) = (opening.task.session.is_empty(), false);
    let end = {
        let driver = GrokDriver { folder: opening.folder.clone(), ..GrokDriver::default() };
        let mut owner = RelayOwner::new(db, &claim, send, out.clone(), heard, driver).with_server_pid(server_pid);
        let end = begin(&mut owner, &opening, &mut sent).unwrap_or_else(|e| e);
        sent |= owner.driver.spoken;
        end
    };
    emit(&out, &finalize_end(db, claim, end, "Grok's panel", fresh && !sent)?);
    Ok(0)
}

fn begin(owner: &mut Owner<'_>, opening: &Opening, sent: &mut bool) -> std::result::Result<PanelEnd, PanelEnd> {
    let task = &opening.task;
    owner.wait_ready()?;
    if task.session.is_empty() {
        let started = match owner.answer("session/new", json!({ "cwd": opening.folder, "mcpServers": [] })) {
            Ok(s) => s, Err(Ok(w)) => return Err(owner.fail(w, "refused")), Err(Err(e)) => return Err(e),
        };
        let Some(session) = started["sessionId"].as_str().filter(|s| safe_session_id(s)) else {
            return Err(owner.fail("Grok did not name a valid session id when it started".into(), "refused"));
        };
        owner.driver.session = session.to_owned();
        owner.seen = true;
    } else {
        if !safe_session_id(&task.session) { return Err(owner.fail(format!("Grok session id {:?} is not safe to resume", task.session), "refused")); }
        owner.driver.session = task.session.clone();
        let already_active = if owner.driver.has_active_field {
            owner.driver.active_session.as_deref() == Some(owner.driver.session.as_str())
        } else {
            owner.driver.relay_sessions.iter().any(|s| s == &owner.driver.session)
        };
        if already_active { owner.seen = true; }
        else {
            let sid = owner.driver.session.clone();
            if !GrokDriver::arm_resume(owner, &sid, Some(&opening.folder)) { return Err(owner.fail("the relay has gone".into(), "gone")); }
        }
    }
    let session = owner.driver.session.clone();
    owner.bind_conversation(&session, "session")?;
    GrokDriver::record_transcript_path(owner);
    if !task.session.is_empty() { GrokDriver::sync_summary_title(owner); }
    owner.emit(&json!({ "open": { "session": session, "resume": !owner.seen } }));
    if !owner.seen {
        let _ = owner.until(opened_timeout("ENTOMATICA_GROK_OPEN_MS"), |o| o.seen || o.driver.resume_failed.is_some())?;
        if let Some(why) = owner.driver.resume_failed.take() { return Err(owner.fail(why, "refused")); }
        if !owner.seen { return Err(owner.fail(if opening.prompt.is_some() { UNOPENED } else { UNOPENED_IDLE }.into(), "unopened")); }
    }
    if let Some(prompt) = &opening.prompt {
        let body = if task.session.is_empty() {
            prepend_brief_preserving_slash("", &brief_note(owner.db, task, "Grok's panel"), prompt).0
        } else { prompt.clone() };
        owner.busy = true; owner.reply.clear(); owner.announced = true;
        owner.event(json!({ "hook_event_name": "UserPromptSubmit", "prompt": prompt }));
        match GrokDriver::ask_prompt(owner, &body, prompt) {
            Ok(req_id) => { *sent = true; owner.driver.prompt_id = Some(req_id); }
            Err(why) => {
                owner.busy = false; owner.announced = false;
                owner.event(json!({ "hook_event_name": "Interrupt" }));
                return Err(owner.fail(format!("Could not send prompt: {why}"), "gone"));
            }
        }
    }
    Ok(owner.run_reopen_loop(opening.prompt.is_none() && !task.session.is_empty(), EVERY))
}

#[cfg(test)]
mod owner_tests {
    use super::*;
    use crate::board::Fields;
    use crate::panel::mock_pair;
    use crate::wire;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc::{self, Receiver};

    fn json_rx(mut from: impl Read + Send + 'static) -> Receiver<Value> {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(&mut from).lines().map_while(std::result::Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(line.trim()) { if tx.send(v).is_err() { break; } }
            }
        });
        rx
    }

    fn recv_until(rx: &Receiver<Value>, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let v = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap_or_else(|e| panic!("timed out waiting for {what}: {e}"));
            if pred(&v) { return v; }
        }
    }

    fn wait_attention(check: &mut Board, id: u32, want: &str, session: Option<&str>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let t = check.task(id).unwrap();
            if t.attention == want && session.is_none_or(|s| t.session == s) { return; }
            assert!(Instant::now() < deadline, "card never reached {want}: {:?}", t.attention);
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn setup_board(prompt: &str, session: &str) -> (tempfile::TempDir, PathBuf, Board, u32, String) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (home_dir, project) = (root.join("home"), root.join("repo"));
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&project).unwrap();
        std::env::set_var("ENTOMATICA_HOME", &home_dir);
        Board::init(&project, 2).unwrap();
        let mut db = Board::open(&project).unwrap();
        let id = db.add(Some("Grok card"), true, false, &Fields {
            provider: Some("grok".into()), place: Some("panel".into()), prompt: Some(prompt.into()), ..Fields::default()
        }).unwrap();
        if !session.is_empty() { db.set_session(id, session).unwrap(); }
        let key = wire::secret().unwrap();
        home::key_put(&key, &db, id).unwrap();
        db.issue(Some(id), &key).unwrap();
        (tmp, project, db, id, key)
    }

    #[test]
    fn fifo_eviction_and_exact_id_matching_prevent_crosstalk() {
        let mut s = GrokState::default();
        for id in ["1", "2", "3"] { s.new_ids.insert(id.into(), (), 2); }
        assert!(!s.new_ids.contains_key("1") && s.new_ids.contains_key("2") && s.new_ids.contains_key("3"));
        assert!(matches_tracked_id(&s, br#"{"jsonrpc":"2.0","id":2,"result":{}}"#));
        assert!(!matches_tracked_id(&s, br#"{"jsonrpc":"2.0","id":20,"result":{"x":2}}"#));
        for (k, v) in [("10", "s-a"), ("11", "s-b"), ("12", "s-c")] { s.ext_prompts.insert(k.into(), v.into(), 2); }
        assert!(!s.ext_prompts.contains_key("10") && s.ext_prompts.contains_key("11") && s.ext_prompts.contains_key("12"));
    }

    #[test]
    fn a_late_answer_to_a_load_that_timed_out_does_not_settle_the_next_one() {
        let (relay, ext) = (GrokRelay::default(), Arc::new(Mutex::new(io::stdout())));
        {
            let mut s = relay.state.lock().unwrap();
            (s.held, s.loads) = (Some((json!(5), "grok-b".into(), Instant::now())), 2);
        }
        assert!(relay.finish_resumed(&ext, &json!({ "id": "ento-relay-load-1", "error": { "message": "late" } })));
        assert_eq!(relay.state.lock().unwrap().held.as_ref().map(|h| h.1.as_str()), Some("grok-b"));
    }

    #[test]
    fn grok_multi_session_active_tracking_arms_resume_when_another_session_is_in_front() {
        let _guard = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, id, key) = setup_board("", "grok-1");
        let ((owner_link, mut mock), (win_owner, win_far)) = (mock_pair(), mock_pair());
        let out_json = json_rx(win_far.recv);
        let out: Out = Arc::new(Mutex::new(Box::new(win_owner.send)));
        let send = |w: &mut wire::Pipe, v: Value| { writeln!(w, "{v}").unwrap(); w.flush().unwrap(); };
        let handle = thread::spawn(move || run_with_link(&mut db, id, 4242, &key, owner_link, win_owner.recv, out));
        recv_until(&out_json, "resume ready", |v| v.get("ready").is_some());
        send(&mut mock.send, json!({ "relay": { "ready": true, "sessions": ["grok-1", "grok-2"], "active": "grok-2" } }));
        let mut line = String::new();
        mock.recv.read_line(&mut line).unwrap();
        let resume_msg: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!((&resume_msg["op"], &resume_msg["sessionId"]), (&json!("resume"), &json!("grok-1")));
        let open = recv_until(&out_json, "resume open", |v| v.get("open").is_some());
        assert_eq!(open["open"]["resume"], json!(true));
        send(&mut mock.send, json!({ "resume": { "loaded": "grok-1" } }));
        let seen = recv_until(&out_json, "resume seen", |v| v.get("seen").is_some());
        assert_eq!(seen["seen"], json!(true));
        wait_attention(&mut Board::open(&project).unwrap(), id, "idle", None);
        drop(mock);
        let _ = recv_until(&out_json, "resume ended", |v| v.get("ended").is_some());
        assert_eq!(handle.join().unwrap().unwrap(), 0);
        drop(win_far.send);

        // Relay tracks session/resume as active_session and broadcasts it to connected owners.
        let relay = GrokRelay::default();
        let (client_tx, client_rx) = mpsc::sync_channel::<String>(8);
        let (_cid, _behind) = relay.connect_client(client_tx).unwrap();
        let greeting: Value = serde_json::from_str(&client_rx.recv().unwrap()).unwrap();
        assert_eq!(greeting["relay"]["active"], Value::Null);
        let to_srv: ToServer = Arc::new(Mutex::new(None));
        let ext_out: ToExtension = Arc::new(Mutex::new(io::stdout()));
        let req = json!({ "jsonrpc": "2.0", "id": 7, "method": "session/resume", "params": { "sessionId": "grok-9" } });
        let _ = relay.on_extension_line(format!("{req}\n").as_bytes(), &to_srv, &ext_out);
        let bcast: Value = serde_json::from_str(&client_rx.recv().unwrap()).unwrap();
        assert_eq!(bcast["extension"], json!({ "method": "session/resume", "session": "grok-9" }));
        assert_eq!(relay.state.lock().unwrap().active_session.as_deref(), Some("grok-9"));
    }

    #[test]
    fn a_resume_without_a_prompt_ends_when_grok_cannot_load_the_conversation() {
        let _guard = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, id, key) = setup_board("", "grok-lost");
        let ((owner_link, mut mock), (win_owner, win_far)) = (mock_pair(), mock_pair());
        let (relay_rx, out_json) = (json_rx(mock.recv), json_rx(win_far.recv));
        let out: Out = Arc::new(Mutex::new(Box::new(win_owner.send)));
        let handle = thread::spawn(move || run_with_link(&mut db, id, 4242, &key, owner_link, win_owner.recv, out));
        writeln!(mock.send, "{}", json!({ "relay": { "ready": true, "sessions": [] } })).unwrap();
        recv_until(&relay_rx, "resume", |v| v["op"] == "resume");
        writeln!(mock.send, "{}", json!({ "resume": { "failed": "grok-lost", "error": { "message": "no such session" } } })).unwrap();
        let ended = recv_until(&out_json, "ended", |v| v.get("ended").is_some());
        assert_eq!(ended["ended"], json!({ "state": "failed", "how": "refused", "why": "no such session" }));
        assert_eq!(handle.join().unwrap().unwrap(), 0);
        assert_eq!(Board::open(&project).unwrap().task(id).unwrap().session, "grok-lost");
        drop(win_far.send);
    }

    #[test]
    fn owner_lifecycle_fresh_prompt_wait_stop_and_disconnect() {
        let _guard = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let send = |w: &mut Pipe, v: Value| { writeln!(w, "{v}").unwrap(); w.flush().unwrap(); };
        {
            let (_tmp, project, mut db, id, key) = setup_board("Write tests", "");
            let ((owner_link, mut mock), (win_owner, mut win_far)) = (mock_pair(), mock_pair());
            let (relay_rx, out_json) = (json_rx(mock.recv), json_rx(win_far.recv));
            let out: Out = Arc::new(Mutex::new(Box::new(win_owner.send)));
            let handle = thread::spawn(move || run_with_link(&mut db, id, 4242, &key, owner_link, win_owner.recv, out));

            assert_eq!(recv_until(&out_json, "ready", |v| v.get("ready").is_some())["ready"]["task"], id);
            send(&mut mock.send, json!({ "relay": { "ready": true, "sessions": [] } }));
            let new_req = recv_until(&relay_rx, "session/new", |_| true);
            assert_eq!(new_req["method"], "session/new");
            let new_id = new_req["id"].as_str().unwrap().to_owned();
            assert!(new_id.starts_with(MARK));
            send(&mut mock.send, json!({ "server": { "id": new_id, "result": { "sessionId": "grok-s1" } } }));
            assert_eq!(recv_until(&out_json, "open", |v| v.get("open").is_some())["open"]["session"], "grok-s1");

            let prompt_req = recv_until(&relay_rx, "session/prompt", |_| true);
            assert_eq!((&prompt_req["method"], &prompt_req["params"]["sessionId"], &prompt_req["quote"]), (&json!("session/prompt"), &json!("grok-s1"), &json!("Write tests")));
            assert!(prompt_req["params"]["prompt"][0]["text"].as_str().unwrap().contains("Write tests"));
            let prompt_id = prompt_req["id"].as_str().unwrap().to_owned();
            send(&mut mock.send, json!({ "sent": { "id": prompt_id, "method": "session/prompt" } }));
            send(&mut mock.send, json!({ "session": "grok-other", "server": { "id": 999, "result": { "stopReason": "end_turn" } } }));
            // Another task's own prompt, answered through the same relay, names no session.
            send(&mut mock.send, json!({ "server": { "id": "ento-1-2", "result": { "stopReason": "end_turn" } } }));
            send(&mut mock.send, json!({ "server": { "method": "session/update", "params": { "sessionId": "grok-s1", "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Working on it." } } } } }));
            send(&mut mock.send, json!({ "server": { "id": 77, "method": "session/request_permission", "params": { "sessionId": "grok-s1" } } }));

            let mut check = Board::open(&project).unwrap();
            wait_attention(&mut check, id, "asked", Some("grok-s1"));
            assert!(relay_rx.recv_timeout(Duration::from_millis(100)).is_err());
            send(&mut mock.send, json!({ "extension": { "resolved": 77, "session": "grok-s1" } }));
            wait_attention(&mut check, id, "working", None);
            send(&mut mock.send, json!({ "server": { "id": prompt_id, "result": { "stopReason": "end_turn" } } }));
            wait_attention(&mut check, id, "idle", None);

            send(&mut win_far.send, json!({ "send": "Second turn" }));
            let send2 = recv_until(&relay_rx, "second prompt", |_| true);
            assert_eq!((&send2["method"], &send2["quote"]), (&json!("session/prompt"), &json!("Second turn")));
            let send2_id = send2["id"].as_str().unwrap().to_owned();
            send(&mut mock.send, json!({ "sent": { "id": send2_id, "method": "session/prompt" } }));
            assert_eq!(recv_until(&out_json, "sent ack", |v| v.get("sent").is_some())["sent"]["session"], "grok-s1");
            send(&mut mock.send, json!({ "server": { "id": send2_id, "result": { "stopReason": "end_turn" } } }));
            wait_attention(&mut check, id, "idle", None);

            // The answer comes before the relay's word that it sent the line, and the window hears of it once.
            send(&mut win_far.send, json!({ "send": "Third turn" }));
            let send3_id = recv_until(&relay_rx, "third prompt", |_| true)["id"].as_str().unwrap().to_owned();
            send(&mut mock.send, json!({ "server": { "id": send3_id, "result": { "stopReason": "end_turn" } } }));
            send(&mut mock.send, json!({ "sent": { "id": send3_id, "method": "session/prompt" } }));
            assert_eq!(recv_until(&out_json, "sent before its word", |v| v.get("sent").is_some())["sent"]["id"], json!(send3_id));
            wait_attention(&mut check, id, "idle", None);

            send(&mut win_far.send, json!({ "send": "Fourth turn" }));
            let send2_id = recv_until(&relay_rx, "fourth prompt", |_| true)["id"].as_str().unwrap().to_owned();
            send(&mut mock.send, json!({ "sent": { "id": send2_id, "method": "session/prompt" } }));
            assert_eq!(recv_until(&out_json, "fourth sent ack", |v| v.get("sent").is_some())["sent"]["id"], json!(send2_id));

            check.conn().execute("UPDATE tasks SET stopped=1 WHERE id=?1", [id]).unwrap();
            let cancel = recv_until(&relay_rx, "cancel", |_| true);
            assert_eq!((&cancel["method"], cancel.get("id"), &cancel["params"]["sessionId"]), (&json!("session/cancel"), None, &json!("grok-s1")));
            send(&mut mock.send, json!({ "server": { "id": send2_id, "result": { "stopReason": "cancelled" } } }));
            let ended = recv_until(&out_json, "ended", |v| v.get("ended").is_some());
            assert_eq!((&ended["ended"]["state"], &ended["ended"]["how"]), (&json!("review"), &json!("stopped")));
            assert_eq!(handle.join().unwrap().unwrap(), 0);
        }
        {
            let (_tmp, project, mut db, id, key) = setup_board("", "grok-existing");
            let ((owner_link, mut mock), (win_owner, win_far)) = (mock_pair(), mock_pair());
            let out_json = json_rx(win_far.recv);
            let out: Out = Arc::new(Mutex::new(Box::new(win_owner.send)));
            let handle = thread::spawn(move || run_with_link(&mut db, id, 4242, &key, owner_link, win_owner.recv, out));
            recv_until(&out_json, "resume ready", |v| v.get("ready").is_some());
            send(&mut mock.send, json!({ "relay": { "ready": true, "sessions": [] } }));
            let mut line = String::new();
            mock.recv.read_line(&mut line).unwrap();
            let resume_msg: Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!((&resume_msg["op"], &resume_msg["sessionId"]), (&json!("resume"), &json!("grok-existing")));
            send(&mut mock.send, json!({ "resume": { "loaded": "grok-existing" } }));
            recv_until(&out_json, "resume open", |v| v.get("open").is_some());
            wait_attention(&mut Board::open(&project).unwrap(), id, "idle", None);
            drop(mock);
            let ended = recv_until(&out_json, "resume ended", |v| v.get("ended").is_some());
            assert_eq!((&ended["ended"]["state"], &ended["ended"]["how"]), (&json!("review"), &json!("gone")));
            assert_eq!(handle.join().unwrap().unwrap(), 0);
            let final_task = Board::open(&project).unwrap().task(id).unwrap();
            assert_eq!((final_task.state.as_str(), final_task.session.as_str()), ("review", "grok-existing"));
            drop(win_far.send);
        }
    }

    #[test]
    fn grok_wait_prompt_extracts_real_prompts_and_falls_back_when_empty() {
        assert_eq!(
            grok_wait_prompt("session/request_permission", &json!({
                "sessionId": "grok-s1",
                "toolCall": {
                    "toolCallId": "tc-1",
                    "title": "Run shell command",
                    "kind": "execute",
                    "rawInput": { "command": "cargo test --locked" }
                },
                "options": [
                    { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                    { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                ]
            })).as_deref(),
            Some("Approve: Run shell command: cargo test --locked (Options: Allow once, Reject)")
        );
        assert_eq!(
            grok_wait_prompt("x.ai/ask_user_question", &json!({
                "sessionId": "grok-s1",
                "questions": [{
                    "question": "Keep existing config format?",
                    "options": [{ "label": "Yes" }, { "label": "Migrate" }]
                }]
            })).as_deref(),
            Some("Keep existing config format? (Options: Yes, Migrate)")
        );
        assert_eq!(
            grok_wait_prompt("x.ai/exit_plan_mode", &json!({
                "sessionId": "grok-s1",
                "planContent": "# Plan\n1. Add parser\n2. Run tests"
            })).as_deref(),
            Some("Approve plan: Plan — 1. Add parser — 2. Run tests")
        );
        assert_eq!(
            grok_wait_prompt("x.ai/mcp/elicit", &json!({
                "sessionId": "grok-s1", "serverName": "linear", "message": "Select project workspace"
            })).as_deref(),
            Some("linear: Select project workspace")
        );
        assert!(is_user_wait_method("x.ai/mcp/elicit"));
        let long = "z".repeat(500);
        let clipped = grok_wait_prompt("session/request_permission", &json!({ "command": long })).unwrap();
        assert!(clipped.chars().count() <= WAIT_PROMPT_MAX && clipped.ends_with('…'), "{clipped}");
        let fake_key = ["xai-", "1234567890abcdefghij"].concat();
        let redacted = grok_wait_prompt("session/request_permission", &json!({
            "command": format!("curl -H 'Authorization: Bearer {fake_key}' https://example.test")
        })).unwrap();
        assert!(!redacted.contains(&fake_key), "{redacted}");
        assert_eq!(grok_wait_prompt("session/request_permission", &json!({ "sessionId": "grok-s1" })), None);
    }

    #[test]
    fn grok_panel_records_real_wait_prompt_and_updates_untitled_task_title() {
        let _guard = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (home_dir, grok_home, project) = (root.join("home"), root.join("grok-home"), root.join("repo"));
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&grok_home).unwrap();
        fs::create_dir_all(&project).unwrap();
        let prev_home = std::env::var_os("ENTOMATICA_HOME");
        let prev_grok = std::env::var_os("GROK_HOME");
        std::env::set_var("ENTOMATICA_HOME", &home_dir);
        std::env::set_var("GROK_HOME", &grok_home);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Board::init(&project, 2).unwrap();
            let mut db = Board::open(&project).unwrap();
            let id = db.add(None, false, false, &Fields {
                provider: Some("grok".into()), place: Some("panel".into()), prompt: Some("Investigate prompt".into()), ..Fields::default()
            }).unwrap();
            let claim = db.claim(Some(id)).unwrap();
            let (near, _far) = mock_pair();
            let (_tx, heard) = mpsc::channel();
            let driver = GrokDriver { session: "grok-s1".into(), folder: forward(&project), ..GrokDriver::default() };
            let mut owner = RelayOwner::new(&mut db, &claim, near.send, stdout_out(), heard, driver);
            assert!(owner.bind_conversation("grok-s1", "session").is_ok());
            owner.busy = true;

            owner.relayed(json!({ "server": {
                "id": 11, "method": "session/request_permission",
                "params": {
                    "sessionId": "grok-s1",
                    "toolCall": { "title": "Edit src/grok_panel.rs", "rawInput": { "file_path": "src/grok_panel.rs" } },
                    "options": [{ "name": "Allow once" }, { "name": "Reject" }]
                }
            } }));
            let task = owner.db.task(id).unwrap();
            assert_eq!(task.attention, "asked");
            assert_eq!(task.line, "Approve: Edit src/grok_panel.rs (Options: Allow once, Reject)");
            assert_eq!(task.said.as_deref(), Some("Approve: Edit src/grok_panel.rs (Options: Allow once, Reject)"));

            // Live session_info_update titles the untitled task even when not busy.
            owner.busy = false;
            owner.relayed(json!({ "server": {
                "method": "session/update",
                "params": {
                    "sessionId": "grok-s1",
                    "update": { "sessionUpdate": "session_info_update", "title": "Fix Grok panel prompt extraction" }
                }
            } }));
            assert_eq!(owner.db.task(id).unwrap().title, "Fix Grok panel prompt extraction");

            // Local summary.json updates untitled title on finish_turn when title changes.
            let enc = crate::util::text::percent_encode(&project.to_string_lossy());
            let sdir = grok_home.join("sessions").join(&enc).join("grok-s1");
            fs::create_dir_all(&sdir).unwrap();
            fs::write(sdir.join("summary.json"), json!({ "generated_title": "Refined Grok summary title" }).to_string()).unwrap();
            GrokDriver::finish_turn(&mut owner, Ok(json!({ "stopReason": "end_turn" })));
            assert_eq!(owner.db.task(id).unwrap().title, "Refined Grok summary title");

            // User-named task is never overwritten.
            owner.db.edit(id, Some("Manual Grok title"), &Fields::default()).unwrap();
            owner.relayed(json!({ "server": {
                "method": "session/update",
                "params": {
                    "sessionId": "grok-s1",
                    "update": { "sessionUpdate": "session_info_update", "title": "Should not overwrite" }
                }
            } }));
            assert_eq!(owner.db.task(id).unwrap().title, "Manual Grok title");
        }));
        match prev_home { Some(v) => std::env::set_var("ENTOMATICA_HOME", v), None => std::env::remove_var("ENTOMATICA_HOME") }
        match prev_grok { Some(v) => std::env::set_var("GROK_HOME", v), None => std::env::remove_var("GROK_HOME") }
        if let Err(p) = outcome { std::panic::resume_unwind(p); }
    }
}
