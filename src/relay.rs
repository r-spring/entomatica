//! `entomatica-codex`: JSON-RPC relay for Codex (`openai.chatgpt`) and shared `RelayHost`
//! infrastructure reused by `entomatica-grok` (`src/grok_panel.rs`).
//!
//! Behaviour follows `wrapper/entomatical-codex.js`, `wrapper/relay-core.js`, and
//! `tools/codex-panel-bridge.cjs` (`r-spring/entomatical` `development/entomatica` at
//! `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee`, GNU GPL v3): program discovery, pass-through,
//! 64 MiB framed forwarding, per-window endpoints, `initialize` gating, `ento-` response holding
//! (only for ids asked by this relay), Goal mode F195 extraction, and late title lookups. Changes:
//! new Rust under `ENTOMATICA_HOME`, strict request-only allowlist (no approvals or budget
//! overrides), and shared `RelayHost` + `RelayCore` + `RelayDriver`.
#[cfg(not(unix))]
use crate::util::fsx;
use crate::{home, program, wire, wrap};
use anyhow::{ensure, Context, Result};
#[cfg(unix)]
use interprocess::local_socket::GenericFilePath;
#[cfg(windows)]
use interprocess::local_socket::GenericNamespaced;
use interprocess::local_socket::{prelude::*, ListenerOptions, Stream};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{env, fs, thread};

pub const NAMES: &str = "codex-program";
pub const FOLDER: &str = "codex-relay";
pub const MARK: &str = "ento-";
pub(crate) const MARK_QUOTED: &str = "\"ento-";
pub(crate) const LOOKED: usize = 4 << 20;
const LONGEST: usize = 64 << 20;
const OWNER_LINE: usize = 16 << 20;
const BEHIND: usize = 4096;
const THEIRS: &str = "entomatical-codex";
const HOST_MARK: &str = "extension-request:";
const UNLISTED_CAP: usize = 64;
const LOOKUPS_CAP: usize = 16;
const OPEN_CAP: usize = 256;
const ASKED_CAP: usize = 512;
const MAX_OWNER_THREADS: usize = 32;
const AUTH_READ_TIMEOUT: Duration = Duration::from_secs(5);
const BUDGET_KEYS: [&str; 7] = ["tokenBudget", "token_budget", "budget", "maxTokens", "max_tokens", "timeBudget", "time_budget"];
const ASKS: [&str; 6] = ["thread/start", "thread/name/set", "turn/start", "turn/interrupt", "thread/goal/get", "thread/goal/set"];
/// Server notices forwarded to owners; first 3 are critical and bypass `LOOKED`.
const NOTICES: [&str; 16] = [
    "\"turn/completed\"", "\"serverRequest/resolved\"", "\"thread/closed\"", "\"turn/started\"",
    "\"thread/status/changed\"", "\"thread/goal/updated\"", "\"thread/goal/cleared\"", "/requestApproval\"",
    "\"item/tool/requestUserInput\"", "\"item/tool/requestOptionPicker\"", "\"item/tool/requestSetupCodexContextPicker\"",
    "\"item/plan/requestImplementation\"", "\"mcpServer/elicitation/request\"", "\"execCommandApproval\"",
    "\"applyPatchApproval\"", "\"agentMessage\"",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayAnnouncement {
    pub relay: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<u32>,
    pub window: u32,
    pub name: String,
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalState {
    #[serde(rename = "threadId")] pub thread_id: String,
    pub objective: String,
    pub status: String,
    #[serde(rename = "tokensUsed")] pub tokens_used: u64,
    #[serde(rename = "timeUsedSeconds")] pub time_used_seconds: u64,
    #[serde(rename = "tokenBudget", skip_serializing_if = "Option::is_none")] pub token_budget: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalEvent { Updated(GoalState), Cleared { thread_id: String } }

fn comma_u64(n: u64) -> String {
    let s = n.to_string();
    s.chars().enumerate().fold(String::with_capacity(s.len() + s.len() / 3), |mut out, (i, ch)| {
        if i > 0 && (s.len() - i) % 3 == 0 { out.push(','); }
        out.push(ch);
        out
    })
}

fn de_opt_u64<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<u64>, D::Error> {
    Ok(Option::<Value>::deserialize(d)?.and_then(|v| {
        v.as_u64().or_else(|| v.as_f64().filter(|f| f.is_finite() && *f >= 0.0 && *f <= u64::MAX as f64).map(|f| f.round() as u64))
    }))
}

#[derive(Deserialize)]
struct RawBudget {
    #[serde(default, rename = "tokenBudget", alias = "token_budget", alias = "tokens", alias = "limit", deserialize_with = "de_opt_u64")]
    tokens: Option<u64>,
}

#[derive(Deserialize)]
struct RawGoal {
    #[serde(default, rename = "threadId", alias = "thread_id")] thread_id: Option<Value>,
    objective: String,
    status: String,
    #[serde(default, rename = "tokensUsed", alias = "tokens_used", deserialize_with = "de_opt_u64")] tokens_used: Option<u64>,
    #[serde(default, rename = "timeUsedSeconds", alias = "time_used_seconds", deserialize_with = "de_opt_u64")] time_used_seconds: Option<u64>,
    #[serde(default, rename = "tokenBudget", alias = "token_budget", deserialize_with = "de_opt_u64")] token_budget: Option<u64>,
    #[serde(default)] budget: Option<Value>,
}

/// Fast byte substring search guarded against empty needles (`windows(0)` panic).
pub(crate) fn contains(haystack: &[u8], needle: &str) -> bool {
    let n = needle.as_bytes();
    if n.is_empty() { return true; }
    if n.len() > haystack.len() { return false; }
    let (mid, end) = (n.len() / 2, haystack.len() - (n.len() - n.len() / 2));
    let (pivot, mut at) = (n[mid], mid);
    while at <= end {
        let Some(off) = haystack[at..=end].iter().position(|&b| b == pivot) else { return false };
        let pos = at + off;
        if &haystack[pos - mid..pos - mid + n.len()] == n { return true; }
        at = pos + 1;
    }
    false
}

/// Case-insensitive ASCII substring search guarded against empty needles.
pub(crate) fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let n = needle.as_bytes();
    n.is_empty() || haystack.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn contains_budget_key(value: &Value, in_budget: bool) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(k, v)| {
            BUDGET_KEYS.iter().any(|b| k.eq_ignore_ascii_case(b))
                || (in_budget && (k.eq_ignore_ascii_case("tokens") || k.eq_ignore_ascii_case("limit")))
                || contains_budget_key(v, in_budget || k.eq_ignore_ascii_case("budget"))
        }),
        Value::Array(items) => items.iter().any(|i| contains_budget_key(i, in_budget)),
        _ => false,
    }
}

pub fn has_budget_override(params: &Value) -> bool { contains_budget_key(params, false) }

impl GoalState {
    pub fn status_label(&self) -> &'static str {
        match self.status.as_str() {
            "active" => "Goal active", "paused" => "Goal paused", "blocked" | "stalled" => "Goal blocked",
            "complete" => "Goal complete", s if contains_ascii_ci(s, "limited") => "Goal limited", _ => "Goal unavailable",
        }
    }
    pub fn needs_attention(&self) -> bool { matches!(self.status.as_str(), "paused" | "blocked" | "stalled") || contains_ascii_ci(&self.status, "limited") }
    pub fn is_resumable(&self) -> bool { matches!(self.status.as_str(), "paused" | "blocked" | "stalled") }
    pub fn budget_percent(&self) -> Option<u8> {
        let b = self.token_budget.filter(|&b| b > 0)?;
        Some(((u128::from(self.tokens_used).saturating_mul(100) + u128::from(b) / 2) / u128::from(b)).min(100) as u8)
    }
    pub fn budget_remaining(&self) -> Option<u64> { self.token_budget.filter(|&b| b > 0).map(|b| b.saturating_sub(self.tokens_used)) }
    pub fn budget_exceeded(&self) -> bool { self.token_budget.is_some_and(|b| b > 0 && self.tokens_used >= b) }
    pub fn elapsed_label(&self) -> String {
        match self.time_used_seconds { 0..=59 => format!("{}s", self.time_used_seconds), 60..=3599 => format!("{}m", self.time_used_seconds / 60), s => format!("{}h", s / 3600) }
    }
    pub fn tokens_label(&self) -> String {
        match self.token_budget.filter(|&b| b > 0) {
            Some(b) => format!("{} / {} tokens", comma_u64(self.tokens_used), comma_u64(b)),
            None if self.tokens_used > 0 => format!("{} tokens", comma_u64(self.tokens_used)),
            None => String::new(),
        }
    }
    pub fn summary(&self) -> String {
        let t = self.tokens_label();
        if t.is_empty() { format!("{} · {}", self.status_label(), self.elapsed_label()) }
        else { format!("{} · {} · {t}", self.status_label(), self.elapsed_label()) }
    }
    pub fn to_fact_json(&self) -> Value {
        let mut obj = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        obj["label"] = json!(self.status_label());
        obj["needsAttention"] = json!(self.needs_attention());
        obj["summary"] = json!(self.summary());
        if let Some(p) = self.budget_percent() { obj["budgetPercent"] = json!(p); }
        if let Some(r) = self.budget_remaining() { obj["budgetRemaining"] = json!(r); }
        if self.budget_exceeded() { obj["budgetExceeded"] = json!(true); }
        obj
    }
}

fn parse_goal_object(expected: Option<&str>, goal: &Value) -> Option<GoalState> {
    let raw: RawGoal = goal.is_object().then(|| serde_json::from_value(goal.clone()).ok())??;
    let goal_tid = raw.thread_id.as_ref().and_then(Value::as_str).filter(|s| !s.is_empty());
    if expected.zip(goal_tid).is_some_and(|(e, a)| e != a) { return None; }
    let status = raw.status.trim();
    if status.is_empty() { return None; }
    let token_budget = raw.token_budget.or_else(|| raw.budget.and_then(|b| serde_json::from_value::<RawBudget>(b).ok())?.tokens);
    Some(GoalState {
        thread_id: goal_tid.or(expected)?.to_owned(), objective: raw.objective, status: status.to_owned(),
        tokens_used: raw.tokens_used.unwrap_or(0), time_used_seconds: raw.time_used_seconds.unwrap_or(0), token_budget,
    })
}

pub fn extract_goal_event(msg: &Value) -> Option<GoalEvent> {
    let (method, params) = (msg.get("method")?.as_str()?, msg.get("params")?);
    let tid = params.get("threadId").or_else(|| params.get("thread_id")).and_then(Value::as_str).filter(|s| !s.is_empty());
    match method {
        "thread/goal/cleared" => Some(GoalEvent::Cleared { thread_id: tid?.to_owned() }),
        "thread/goal/updated" => match params.get("goal")? {
            g if g.is_null() => Some(GoalEvent::Cleared { thread_id: tid?.to_owned() }),
            g => Some(GoalEvent::Updated(parse_goal_object(tid, g)?)),
        },
        _ => None,
    }
}

pub fn extract_goal_result(expected_thread: &str, result: &Value) -> Option<Option<GoalState>> {
    if expected_thread.is_empty() { return None; }
    match result.get("goal")? { g if g.is_null() => Some(None), g => Some(Some(parse_goal_object(Some(expected_thread), g)?)) }
}

// ---------------------------------------------------------------------------
// Shared RelayHost + RelayCore (reused by Codex relay and Grok relay)
// ---------------------------------------------------------------------------

pub(crate) type ToServer = Arc<Mutex<Option<ChildStdin>>>;
pub(crate) type ToExtension = Arc<Mutex<io::Stdout>>;
pub(crate) enum LineRead { Line(String), TooLong, BadUtf8, Eof }
pub(crate) enum Piece<'a> { Whole(&'a [u8]), Part(&'a [u8], bool) }

pub(crate) fn lines_bounded(from: &mut impl BufRead, limit: usize, mut on: impl FnMut(Piece) -> bool) {
    let (mut line, mut over) = (Vec::new(), false);
    loop {
        let buf = match from.fill_buf() { Ok(b) => b, Err(e) if e.kind() == io::ErrorKind::Interrupted => continue, Err(_) => &[] };
        if buf.is_empty() {
            if over { on(Piece::Part(&line, true)); } else if !line.is_empty() { on(Piece::Whole(&line)); }
            return;
        }
        let (take, end) = buf.iter().position(|&b| b == b'\n').map_or((buf.len(), false), |i| (i + 1, true));
        let piece = &buf[..take];
        let go = if over { over = !end; on(Piece::Part(piece, end)) }
            else if line.len() + take > limit {
                over = !end;
                let held = std::mem::take(&mut line);
                (held.is_empty() || on(Piece::Part(&held, false))) && on(Piece::Part(piece, end))
            } else {
                line.extend_from_slice(piece);
                if end { let go = on(Piece::Whole(&line)); line.clear(); go } else { true }
            };
        from.consume(take);
        if !go { return; }
    }
}

pub(crate) fn read_line_bounded(from: &mut impl BufRead, limit: usize) -> LineRead {
    let mut out = LineRead::Eof;
    lines_bounded(from, limit, |p| match p {
        Piece::Whole(b) => { out = String::from_utf8(b.to_vec()).map_or(LineRead::BadUtf8, LineRead::Line); false }
        Piece::Part(_, end) => { if end { out = LineRead::TooLong; } !end }
    });
    out
}

pub(crate) fn parsed(line: &[u8]) -> Option<Value> { serde_json::from_slice::<Value>(line.trim_ascii_end()).ok().filter(Value::is_object) }

pub(crate) fn match_notice(line: &[u8], notices: &[&str], critical: usize, log: fn(&str)) -> bool {
    match notices.iter().position(|n| contains(line, n)) {
        Some(i) if i < critical => true,
        Some(_) if line.len() <= LOOKED => true,
        Some(_) => { log(&format!("skipped oversized server notice ({} bytes)", line.len())); false }
        None => false,
    }
}

pub(crate) fn write_to_server(to: &ToServer, bytes: &[u8]) -> bool {
    to.lock().ok().is_some_and(|mut s| s.as_mut().is_some_and(|w| w.write_all(bytes).and_then(|()| w.flush()).is_ok()))
}
pub(crate) fn write_to_ext(ext: &ToExtension, bytes: &[u8]) -> bool {
    ext.lock().ok().is_some_and(|mut w| w.write_all(bytes).and_then(|()| w.flush()).is_ok())
}
pub(crate) fn refuse(send: &SyncSender<String>, id: &Value, why: &str) {
    let _ = send.try_send(format!("{}\n", json!({ "refused": { "id": id, "why": why } })));
}

/// The owners let go because they stopped reading.
pub(crate) type Behind = Arc<Mutex<HashSet<u64>>>;

#[derive(Default)]
pub(crate) struct Clients { list: Vec<(u64, SyncSender<String>)>, next: u64, pub(crate) behind: Behind }
impl Clients {
    pub(crate) fn is_empty(&self) -> bool { self.list.is_empty() }
    pub(crate) fn add(&mut self, greeting: &Value, tx: SyncSender<String>) -> u64 {
        self.next += 1;
        let _ = tx.try_send(format!("{greeting}\n"));
        self.list.push((self.next, tx));
        self.next
    }
    pub(crate) fn remove(&mut self, id: u64) { self.list.retain(|(n, _)| *n != id); if let Ok(mut b) = self.behind.lock() { b.remove(&id); } }
    pub(crate) fn broadcast(&mut self, msg: &Value) {
        if self.list.is_empty() { return; }
        let line = format!("{msg}\n");
        let behind = &self.behind;
        self.list.retain(|(id, to)| match to.try_send(line.clone()) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => { if let Ok(mut b) = behind.lock() { b.insert(*id); } false }
            Err(TrySendError::Disconnected(_)) => false,
        });
    }
}

#[derive(Default)]
pub(crate) struct RelayCore { pub init: Option<Value>, pub ready: bool, pub clients: Clients, pub asked: HashSet<String>, asked_order: VecDeque<String> }
impl RelayCore {
    pub(crate) fn note_init(&mut self, msg: &Value) {
        if !self.ready && msg["method"] == "initialize" && msg.get("id").is_some_and(|v| !v.is_null()) { self.init = Some(msg["id"].clone()); }
    }
    pub(crate) fn check_ready(&mut self, msg: &Value) {
        if !self.ready && msg.get("result").is_some() && self.init.as_ref() == msg.get("id") {
            self.ready = true;
            self.clients.broadcast(&json!({ "relay": { "ready": true } }));
        }
    }
    pub(crate) fn insert_asked(&mut self, id: String) {
        if self.asked.insert(id.clone()) {
            self.asked_order.push_back(id);
            while self.asked_order.len() > ASKED_CAP {
                if let Some(old) = self.asked_order.pop_front() { self.asked.remove(&old); }
            }
        }
    }
    pub(crate) fn remove_asked(&mut self, id: &str) {
        if self.asked.remove(id) {
            if let Some(i) = self.asked_order.iter().position(|k| k == id) { self.asked_order.remove(i); }
        }
    }
    pub(crate) fn take_asked(&mut self, msg: &Value) -> bool {
        let Some(id) = msg["id"].as_str() else { return false };
        if self.asked.remove(id) {
            if let Some(i) = self.asked_order.iter().position(|k| k == id) { self.asked_order.remove(i); }
            true
        } else { false }
    }
}

pub(crate) fn unwrap_window_pid(wrapper_hints: &[&str]) -> Option<u32> {
    if let Ok(raw) = env::var("ENTOMATICA_WINDOW_PID") {
        if let Ok(pid) = raw.trim().parse::<u32>() {
            if pid > 0 { return Some(pid); }
        }
    }
    let above = program::above(4);
    let is_shim = |cmd: &str| {
        let low = cmd.to_ascii_lowercase();
        wrapper_hints.iter().any(|h| contains_ascii_ci(&low, h))
            || (cfg!(windows) && (low.ends_with("cmd.exe") || low.contains("cmd.exe ") || low.contains("\\cmd.exe")))
    };
    let mut idx = 0;
    while idx < above.len().saturating_sub(1) && idx < 3 && is_shim(&above[idx].1) {
        idx += 1;
    }
    if idx == 0 && above.len() > 2 && wrapper_hints.iter().any(|h| contains_ascii_ci(&above[1].1, h)) {
        idx = 2;
    }
    above.get(idx).map(|(pid, _)| *pid)
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() { return false; }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) { diff |= x ^ y; }
    diff == 0
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let parent = path.parent().context("relay announcement has no parent directory")?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("relay");
        let suffix = wire::secret()?;
        let tmp = parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), &suffix[..12]));
        let write_res = (|| -> Result<()> {
            let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        if let Err(err) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fsx::atomic_write(path, bytes)
    }
}

pub(crate) fn is_other_exe(path: &Path, me: Option<&Path>) -> bool {
    #[cfg(unix)] let ok = { use std::os::unix::fs::PermissionsExt; path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) };
    #[cfg(not(unix))] let ok = path.is_file();
    // Nor a copy of one of Entomatica's own, which would start itself again without end: the sidebar
    // keeps them in Entomatica's own folder.
    let ours = path.file_stem().and_then(|n| n.to_str()).is_some_and(|n| ["entomatica-codex", "entomatica-grok", "entomatica-claude"].iter().any(|o| n.to_ascii_lowercase().starts_with(o)));
    ok && !ours && path.canonicalize().ok().as_deref() != me
}

pub(crate) fn path_dirs() -> Vec<PathBuf> {
    env::split_paths(&env::var_os("PATH").unwrap_or_default()).filter(|f| f.is_absolute()).collect()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn find_program(
    label: &str, bin: &str, names_file: &str, prefer: Option<PathBuf>, prefer_if: fn(&Path) -> bool,
    before_path: Option<PathBuf>, after_path: Option<PathBuf>, hint: &str, log: fn(&str),
) -> std::result::Result<PathBuf, String> {
    let me = env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    let exe = if cfg!(windows) { format!("{bin}.exe") } else { bin.to_owned() };
    let (folders, file) = (path_dirs(), home::dir().map(|d| d.join(names_file)));
    if let Ok(f) = &file {
        if let Ok(text) = fs::read_to_string(f) {
            let named = PathBuf::from(text.lines().next().unwrap_or_default().trim());
            let there = named.is_absolute() && is_other_exe(&named, me.as_deref());
            if let (Some(p), true) = (&prefer, !there || prefer_if(&named)) { return Ok(p.clone()); }
            if there { return Ok(named); }
            log(&format!("{} does not name a {label} program this can start ({}), so {bin} is looked for on PATH", f.display(), named.display()));
        }
    }
    if let Some(bp) = before_path.filter(|p| p.is_absolute() && is_other_exe(p, me.as_deref())) { return Ok(bp); }
    let where_ = file.as_ref().map_or_else(|_| names_file.to_owned(), |f| f.display().to_string());
    for found in prefer.into_iter().chain(folders.iter().map(|f| f.join(&exe))) {
        if is_other_exe(&found, me.as_deref()) {
            log(&format!("{where_} names no {label} program, so the first {bin} on PATH runs: {}", found.display()));
            return Ok(found);
        }
    }
    if let Some(ap) = after_path.filter(|p| is_other_exe(p, me.as_deref())) {
        log(&format!("{where_} names no {label} program, so {} runs", ap.display()));
        return Ok(ap);
    }
    Err(format!("there is no {label} program to run. Write the full path of {hint} on the first line of {where_}, or put {bin} on PATH"))
}

pub(crate) fn pass_through(real: &Path, args: &[OsString], log: fn(&str)) -> ExitCode {
    #[cfg(unix)] { use std::os::unix::process::CommandExt; let e = Command::new(real).args(args).exec(); log(&format!("could not start {}: {e}", real.display())); ExitCode::from(127) }
    #[cfg(not(unix))] {
        let mut cmd = Command::new(real);
        cmd.args(args);
        if !program::has_console() { program::windowless(&mut cmd); }
        match cmd.spawn() {
            Ok(c) => { wrap::end_together(&c); wrap::code(wrap::wait(c)) }
            Err(e) => { log(&format!("could not start {}: {e}", real.display())); ExitCode::from(127) }
        }
    }
}

pub(crate) fn announced_in(folder: &str, window: u32) -> Result<PathBuf> { Ok(home::folder(folder)?.join(format!("{window}.json"))) }

pub(crate) fn read_announcement_in(folder: &str, window: u32) -> Result<RelayAnnouncement> {
    let file = announced_in(folder, window)?;
    let text = fs::read_to_string(&file).with_context(|| format!("no relay has said that it serves window {window} ({} is missing)", file.display()))?;
    let info: RelayAnnouncement = serde_json::from_str(&text).context("the relay's note is damaged")?;
    ensure!(info.window == window, "the relay's note names another window");
    ensure!(!info.name.is_empty() && !info.token.is_empty(), "the relay's note is damaged");
    Ok(info)
}

pub(crate) fn connect_window(folder: &str, window: u32, token_override: Option<&str>) -> Result<wire::Link> {
    Ok(connect_window_pid(folder, window, token_override)?.0)
}

pub(crate) fn connect_window_pid(folder: &str, window: u32, token_override: Option<&str>) -> Result<(wire::Link, u32)> {
    let info = read_announcement_in(folder, window)?;
    let token = token_override.unwrap_or(&info.token);
    #[cfg(windows)] let stream = Stream::connect(info.name.as_str().to_ns_name::<GenericNamespaced>()?);
    #[cfg(unix)] let stream = Stream::connect(Path::new(&info.name).to_fs_name::<GenericFilePath>()?);
    let mut link = wire::Link::new(stream.context("the relay that said it serves this window has gone")?);
    link.send.write_all(format!("{token}\n").as_bytes())?;
    link.send.flush()?;
    Ok((link, info.server.unwrap_or(info.relay)))
}

pub(crate) trait RelayDriver: Send + Sync + 'static {
    const FOLDER: &'static str;
    const PIPE_PREFIX: &'static str;
    const PANEL_NAME: &'static str;
    fn log(&self, msg: &str);
    fn window_pid(&self) -> Option<u32> { program::parent_id() }
    fn connect_client(&self, tx: SyncSender<String>) -> Option<(u64, Behind)>;
    fn disconnect_client(&self, id: u64);
    fn on_extension_line(&self, line: &[u8], to: &ToServer, ext: &ToExtension) -> bool;
    fn on_server_line(&self, line: &[u8], to: &ToServer, ext: &ToExtension) -> bool;
    fn on_owner_message(&self, client: u64, msg: Value, reply: &SyncSender<String>, to: &ToServer, ext: &ToExtension);
}

struct OwnerSlot(Arc<AtomicUsize>);
impl Drop for OwnerSlot { fn drop(&mut self) { self.0.fetch_sub(1, Ordering::AcqRel); } }

struct Served { file: PathBuf, token: String, #[cfg(unix)] socket: PathBuf }
impl Served {
    fn clean(&self) {
        if fs::read_to_string(&self.file).is_ok_and(|t| serde_json::from_str::<Value>(&t).is_ok_and(|v| v["token"] == self.token)) {
            let _ = fs::remove_file(&self.file);
        }
        #[cfg(unix)] let _ = fs::remove_file(&self.socket);
    }
}

/// Writes an owner what is sent to it, until its connection ends or it is let go. That it is told,
/// last: a connection that only falls silent would leave its task Working for good.
fn pass_on(queue: &mpsc::Receiver<String>, out: &mut impl Write, behind: &Behind, me: u64) {
    for l in queue {
        if out.write_all(l.as_bytes()).and_then(|()| out.flush()).is_err() { break; }
        if behind.lock().is_ok_and(|mut b| b.remove(&me)) {
            let _ = writeln!(out, "{}", json!({ "relay": { "behind": true } })).and_then(|()| out.flush());
            break;
        }
    }
}

fn handle_owner<D: RelayDriver>(mut stream: Stream, token: &str, driver: Arc<D>, to: ToServer, ext: ToExtension) {
    let _ = stream.set_recv_timeout(Some(AUTH_READ_TIMEOUT));
    let (authed, leftover) = {
        let mut rdr = BufReader::new(&mut stream);
        let ok = matches!(read_line_bounded(&mut rdr, 256), LineRead::Line(first) if ct_eq(first.trim_end().as_bytes(), token.as_bytes()));
        (ok, rdr.buffer().to_vec())
    };
    if !authed { return; }
    let _ = stream.set_recv_timeout(None);
    let link = wire::Link::new(stream);
    let mut recv = BufReader::new(io::Cursor::new(leftover).chain(link.recv));
    let (send, queue) = mpsc::sync_channel::<String>(BEHIND);
    let Some((me, behind)) = driver.connect_client(send.clone()) else { return };
    let mut out = link.send.clone();
    thread::spawn(move || pass_on(&queue, &mut out, &behind, me));
    loop {
        let line = match read_line_bounded(&mut recv, OWNER_LINE) {
            LineRead::Eof => break,
            LineRead::TooLong => { refuse(&send, &Value::Null, "A line is longer than the relay accepts"); continue; }
            LineRead::BadUtf8 => { refuse(&send, &Value::Null, "A line is not valid UTF-8"); continue; }
            LineRead::Line(l) => l,
        };
        if line.trim().is_empty() { continue; }
        let Some(msg) = parsed(line.as_bytes()) else { refuse(&send, &Value::Null, "A line that is not a JSON object"); continue; };
        driver.on_owner_message(me, msg, &send, &to, &ext);
    }
    driver.disconnect_client(me);
}

fn serve_endpoint<D: RelayDriver>(driver: &Arc<D>, to: &ToServer, ext: &ToExtension, server_pid: u32) -> Result<Served> {
    let window = driver.window_pid().context("the window that started this program cannot be found")?;
    let (file, token, tag) = (announced_in(D::FOLDER, window)?, wire::secret()?, wire::secret()?);
    #[cfg(windows)] let (name, listener) = {
        let name = format!("{}-{tag}", D::PIPE_PREFIX);
        let l = ListenerOptions::new().name(name.as_str().to_ns_name::<GenericNamespaced>()?).create_sync().context("could not open the board's pipe")?;
        (name, l)
    };
    #[cfg(unix)] let (name, listener, socket) = {
        use std::os::unix::fs::PermissionsExt;
        if let Some(dir) = file.parent() { let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700)); }
        let socket = file.with_file_name(format!("{}.sock", &tag[..16]));
        let l = ListenerOptions::new().name(socket.as_path().to_fs_name::<GenericFilePath>()?).create_sync().context("could not open the board's socket")?;
        let _ = fs::set_permissions(&socket, fs::Permissions::from_mode(0o600));
        (socket.to_string_lossy().into_owned(), l, socket)
    };
    let bytes = serde_json::to_vec(&RelayAnnouncement { relay: std::process::id(), server: Some(server_pid), window, name, token: token.clone() })?;
    if let Err(err) = write_private_atomic(&file, &bytes) { #[cfg(unix)] let _ = fs::remove_file(&socket); return Err(err); }
    let (drv, to, ext, kept) = (Arc::clone(driver), Arc::clone(to), Arc::clone(ext), token.clone());
    thread::spawn(move || {
        let active = Arc::new(AtomicUsize::new(0));
        let mut errors = 0u32;
        for stream in listener.incoming() {
            let stream = match stream {
                Ok(s) => { errors = 0; s }
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted) && errors < 19 => {
                    errors += 1; thread::sleep(Duration::from_millis(50)); continue;
                }
                Err(e) => { drv.log(&format!("stopped accepting owner connections: {e}")); break; }
            };
            if active.fetch_add(1, Ordering::AcqRel) >= MAX_OWNER_THREADS {
                active.fetch_sub(1, Ordering::AcqRel);
                continue;
            }
            let (slot, drv, to, ext, tok) = (OwnerSlot(Arc::clone(&active)), Arc::clone(&drv), Arc::clone(&to), Arc::clone(&ext), kept.clone());
            thread::spawn(move || { let _slot = slot; handle_owner(stream, &tok, drv, to, ext); });
        }
    });
    Ok(Served { file, token, #[cfg(unix)] socket })
}

fn pipe_stream<R: io::Read, T>(from: R, sink: &Mutex<T>, mut on_whole: impl FnMut(&[u8]) -> bool, mut write_part: impl FnMut(&mut T, &[u8]) -> bool) {
    let (mut input, mut held) = (BufReader::with_capacity(1 << 16, from), None);
    lines_bounded(&mut input, LONGEST, |p| match p {
        Piece::Whole(line) => on_whole(line),
        Piece::Part(part, end) => {
            if held.is_none() { held = sink.lock().ok(); }
            let ok = held.as_mut().is_some_and(|g| write_part(&mut **g, part));
            if end { held = None; }
            ok
        }
    });
}

pub(crate) fn relay_main<D: RelayDriver>(
    find: fn() -> std::result::Result<PathBuf, String>, is_serving: fn(&[OsString]) -> bool, make_driver: fn() -> D, log: fn(&str),
) -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let real = match find() { Ok(r) => r, Err(why) => { log(&why); return ExitCode::from(127); } };
    if !is_serving(&args) { return pass_through(&real, &args, log); }
    let driver = Arc::new(make_driver());
    let mut cmd = Command::new(&real);
    cmd.args(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    program::windowless(&mut cmd);
    wrap::end_with_me(&mut cmd);
    let mut child = match cmd.spawn() { Ok(c) => c, Err(e) => { driver.log(&format!("could not start {}: {e}", real.display())); return ExitCode::from(127); } };
    wrap::end_together(&child);
    let server_pid = child.id();
    let to: ToServer = Arc::new(Mutex::new(child.stdin.take()));
    let Some(from) = child.stdout.take() else { return wrap::code(wrap::wait(child)); };
    let ext: ToExtension = Arc::new(Mutex::new(io::stdout()));
    let served = serve_endpoint(&driver, &to, &ext, server_pid).map_err(|e| driver.log(&format!("the board cannot reach {} in this window: {e:#}", D::PANEL_NAME))).ok();
    let (drv_e, to_e, ext_e) = (Arc::clone(&driver), Arc::clone(&to), Arc::clone(&ext));
    thread::spawn(move || {
        pipe_stream(io::stdin().lock(), &*to_e, |l| drv_e.on_extension_line(l, &to_e, &ext_e),
            |s, p| s.as_mut().is_some_and(|w| w.write_all(p).and_then(|()| w.flush()).is_ok()));
        if let Ok(mut s) = to_e.lock() { s.take(); }
    });
    let (done, passed) = mpsc::channel();
    thread::spawn(move || {
        pipe_stream(from, &*ext, |l| driver.on_server_line(l, &to, &ext), |w, p| w.write_all(p).and_then(|()| w.flush()).is_ok());
        let _ = done.send(());
    });
    let status = wrap::wait(child);
    if let Some(s) = &served { s.clean(); }
    let _ = passed.recv_timeout(Duration::from_secs(3));
    wrap::code(status)
}

// ---------------------------------------------------------------------------
// Codex relay driver (`entomatica-codex`)
// ---------------------------------------------------------------------------

fn say(text: &str) { wrap::say("entomatica-codex", text); }
fn in_extension(path: &Path) -> bool { path.components().any(|c| c.as_os_str().to_string_lossy().starts_with("openai.chatgpt-")) }
fn real_codex() -> std::result::Result<PathBuf, String> {
    let me = env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    let name = if cfg!(windows) { "codex.exe" } else { "codex" };
    let own = path_dirs().last().filter(|f| in_extension(f)).map(|f| f.join(name)).filter(|f| is_other_exe(f, me.as_deref()));
    find_program("Codex", "codex", NAMES, own, in_extension, None, None, "the Codex extension's own codex", say)
}
fn serving(args: &[OsString]) -> bool {
    let words: Vec<&str> = args.iter().map(|a| a.to_str().unwrap_or("")).collect();
    let Some(at) = words.iter().position(|&w| w == "app-server") else { return false };
    let after = &words[at + 1..];
    const SKIP: [&str; 9] = ["daemon", "proxy", "generate-ts", "generate-json-schema", "help", "--help", "-h", "--print-startup-config", "--startup-oauth"];
    !after.iter().any(|w| SKIP.contains(w))
        && after.iter().position(|&w| w == "--listen").and_then(|i| after.get(i + 1)).copied()
            .or_else(|| after.iter().find_map(|w| w.strip_prefix("--listen="))).is_none_or(|l| l == "stdio://")
}

struct Unlisted { thread: String, lookups: Vec<Vec<u8>> }
#[derive(Default)]
struct CodexState { core: RelayCore, unlisted: VecDeque<Unlisted>, open: Vec<String> }
impl CodexState {
    /// The threads the extension has open, for an owner that comes later: it names a thread as its tab opens, not again.
    fn note_open(&mut self, method: &str, thread: &str) {
        match method {
            "thread/resume" if !self.open.iter().any(|t| t == thread) => {
                if self.open.len() >= OPEN_CAP { self.open.remove(0); }
                self.open.push(thread.to_owned());
            }
            "thread/unsubscribe" | "thread/stop" | "thread/archive" | "thread/delete" => self.open.retain(|t| t != thread),
            _ => {}
        }
    }
    fn keep(&mut self, msg: &Value, line: &[u8]) -> bool {
        if msg["method"] != "thread/list" || !msg["id"].as_str().is_some_and(|s| s.starts_with(HOST_MARK)) { return false; }
        let Some(thread) = msg["params"]["includedThreadIds"].as_array().and_then(|a| match a.as_slice() { [t] => t.as_str(), _ => None }) else { return false };
        let Some(u) = self.unlisted.iter_mut().find(|u| u.thread == thread) else { return false };
        if u.lookups.len() < LOOKUPS_CAP { u.lookups.push(line.to_vec()); }
        true
    }
    fn listed(&mut self, msg: &Value) -> Vec<Vec<u8>> {
        let p = &msg["params"];
        if msg["method"] != "item/completed" || p["item"]["type"] != "userMessage" { return Vec::new(); }
        self.unlisted.iter().position(|u| p["threadId"] == u.thread.as_str()).and_then(|i| self.unlisted.remove(i)).map_or_else(Vec::new, |u| u.lookups)
    }
}

#[derive(Default)]
struct CodexDriver { state: Mutex<CodexState> }
impl RelayDriver for CodexDriver {
    const FOLDER: &'static str = FOLDER;
    const PIPE_PREFIX: &'static str = "entomatica-codex";
    const PANEL_NAME: &'static str = "Codex's panel";
    fn log(&self, msg: &str) { say(msg); }
    fn window_pid(&self) -> Option<u32> { unwrap_window_pid(&[THEIRS]) }
    fn connect_client(&self, tx: SyncSender<String>) -> Option<(u64, Behind)> {
        let mut s = self.state.lock().ok()?;
        let greeting = json!({ "relay": { "ready": s.core.ready, "threads": s.open } });
        Some((s.core.clients.add(&greeting, tx), s.core.clients.behind.clone()))
    }
    fn disconnect_client(&self, id: u64) { if let Ok(mut s) = self.state.lock() { s.core.clients.remove(id); } }

    fn on_extension_line(&self, line: &[u8], to: &ToServer, _ext: &ToExtension) -> bool {
        let has_thread = contains(line, "\"threadId\"") || contains(line, "\"conversationId\"");
        let (has_included, has_init) = (contains(line, "\"includedThreadIds\""), contains(line, "\"initialize\""));
        let msg = (has_thread || has_included || has_init).then(|| parsed(line)).flatten();
        if let (Some(m), true) = (&msg, has_init || has_included) {
            if let Ok(mut s) = self.state.lock() {
                if has_init { s.core.note_init(m); }
                if has_included && s.keep(m, line) { return true; }
            }
        }
        let sent = write_to_server(to, line);
        if let (true, Some(m)) = (has_thread, &msg) {
            let p = &m["params"];
            let thread = p["threadId"].as_str().or_else(|| p["conversationId"].as_str());
            if let (Some(method), Some(thread), true) = (m["method"].as_str(), thread, m.get("id").is_some_and(|v| !v.is_null())) {
                if let Ok(mut s) = self.state.lock() {
                    s.note_open(method, thread);
                    s.core.clients.broadcast(&json!({ "extension": { "method": method, "thread": thread } }));
                }
            }
        }
        sent
    }

    fn on_server_line(&self, line: &[u8], to: &ToServer, ext: &ToExtension) -> bool {
        let (ready, owners, init, unlisted, has_asked) = self.state.lock().map_or((true, false, false, false, false), |s| {
            (s.core.ready, !s.core.clients.is_empty(), s.core.init.is_some(), !s.unlisted.is_empty(), !s.core.asked.is_empty())
        });
        let (ours, has_method) = (has_asked && contains(line, MARK_QUOTED), (owners || unlisted) && contains(line, "\"method\""));
        let wanted = owners && has_method && match_notice(line, &NOTICES, 3, say);
        let answer = !ready && init && contains(line, "\"result\"");
        let first = unlisted && has_method && contains(line, "\"item/completed\"") && contains(line, "\"userMessage\"");
        let Some(message) = (ours || wanted || answer || first).then(|| parsed(line)).flatten() else { return write_to_ext(ext, line); };
        let response = message.get("method").is_none();
        if ours && response {
            if let Ok(mut s) = self.state.lock() {
                if s.core.take_asked(&message) {
                    if let Some(thread) = message["result"]["thread"]["id"].as_str() {
                        if s.unlisted.len() >= UNLISTED_CAP { s.unlisted.pop_front(); }
                        s.unlisted.push_back(Unlisted { thread: thread.to_owned(), lookups: Vec::new() });
                    }
                    s.core.clients.broadcast(&json!({ "server": message }));
                    return true;
                }
            }
        }
        let went = write_to_ext(ext, line);
        if wanted || (answer && response) || first {
            if let Ok(mut s) = self.state.lock() {
                if wanted { s.core.clients.broadcast(&json!({ "server": message })); }
                if answer && response { s.core.check_ready(&message); }
                let lookups = if first { s.listed(&message) } else { Vec::new() };
                if !lookups.is_empty() { let to = Arc::clone(to); thread::spawn(move || lookups.iter().all(|l| write_to_server(&to, l))); }
            }
        }
        went
    }

    fn on_owner_message(&self, _client: u64, mut msg: Value, reply: &SyncSender<String>, to: &ToServer, _ext: &ToExtension) {
        let (id, method) = (msg.get("id").cloned().unwrap_or(Value::Null), msg["method"].as_str());
        let ok = method.is_some_and(|m| ASKS.contains(&m)) && id.as_str().is_some_and(|i| i.starts_with(MARK) && i.len() <= 100);
        if !ok || msg.get("result").is_some() || msg.get("error").is_some() {
            return refuse(reply, &id, "Only thread/start, thread/name/set, turn/start, turn/interrupt, thread/goal/get and thread/goal/set may be asked, each with an id that begins ento-");
        }
        if method == Some("thread/goal/set") && has_budget_override(&msg["params"]) {
            return refuse(reply, &id, "Goal budget overrides are not permitted through the relay");
        }
        {
            let Ok(mut s) = self.state.lock() else { return };
            if !s.core.ready { return refuse(reply, &id, "The extension's own initialize has not been answered yet"); }
            if let Some(id_str) = id.as_str() { s.core.insert_asked(id_str.to_owned()); }
        }
        msg["jsonrpc"] = json!("2.0");
        if !write_to_server(to, format!("{msg}\n").as_bytes()) {
            if let (Some(id_str), Ok(mut s)) = (id.as_str(), self.state.lock()) { s.core.remove_asked(id_str); }
            refuse(reply, &id, "The server has gone");
        }
    }
}

pub fn codex() -> ExitCode { relay_main(real_codex, serving, CodexDriver::default, say) }
#[allow(dead_code)]
pub fn announced(window: u32) -> Result<PathBuf> { announced_in(FOLDER, window) }
pub fn connect_pid(window: u32) -> Result<(wire::Link, u32)> { connect_window_pid(FOLDER, window, None) }

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn budget_override_guard_checks_nested_and_case_insensitive_keys() {
        assert!(!has_budget_override(&json!({ "threadId": "t", "status": "active", "objective": "keep budget under control" })));
        for payload in [
            json!({ "threadId": "t", "tokenBudget": 100 }), json!({ "threadId": "t", "goal": { "tokenBudget": 100 } }),
            json!({ "threadId": "t", "goal": { "TOKEN_BUDGET": 100 } }), json!({ "threadId": "t", "goal": { "maxTokens": 100 } }),
            json!({ "threadId": "t", "budget": { "tokens": 100 } }), json!({ "threadId": "t", "goal": { "budget": { "limit": 100 } } }),
            json!({ "threadId": "t", "goals": [{ "time_budget": 10 }] }),
        ] { assert!(has_budget_override(&payload), "{payload}"); }
        assert!(contains(b"abc", "") && contains_ascii_ci("abc", ""));
    }

    // The sidebar runs a copy of this program from Entomatica's home, so the file or the PATH can
    // name another copy. It would start itself again without end.
    #[test]
    fn the_real_program_is_never_another_copy_of_this_one() {
        let temp = tempfile::tempdir().unwrap();
        for (name, real) in [("codex", true), ("entomatica-codex", false), ("entomatica-codex-1766680000000-in-use", false)] {
            let file = temp.path().join(format!("{name}{}", env::consts::EXE_SUFFIX));
            fs::write(&file, "").unwrap();
            #[cfg(unix)]
            fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            assert_eq!(is_other_exe(&file, None), real, "{name}");
        }
    }

    #[test]
    #[ignore = "run by the test below, with nobody reading its error output"]
    fn says_something() { say("said to nobody"); }

    #[test]
    fn an_error_output_nobody_reads_does_not_end_the_program() {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let mut command = Command::new(env::current_exe().unwrap());
        command.args(["relay::tests::says_something", "--exact", "--ignored", "--nocapture"]);
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(writer);
        assert!(program::windowless(&mut command).status().unwrap().success());
    }

    #[test]
    fn read_line_bounded_drains_long_and_skips_bad_utf8_without_splitting() {
        let mut data = b"1234567890abcdef\n".to_vec();
        data.extend_from_slice(&[0xff, 0xfe, b'\n']);
        data.extend_from_slice(b"ok\n");
        let mut reader = BufReader::with_capacity(4, Cursor::new(data));
        assert!(matches!(read_line_bounded(&mut reader, 8), LineRead::TooLong));
        assert!(matches!(read_line_bounded(&mut reader, 8), LineRead::BadUtf8));
        assert!(matches!(read_line_bounded(&mut reader, 8), LineRead::Line(s) if s == "ok\n"));
        assert!(matches!(read_line_bounded(&mut reader, 8), LineRead::Eof));
    }

    // One that stopped reading is told so, last, once it reads again: silence would leave its task
    // Working for good.
    #[test]
    fn an_owner_that_fell_behind_is_let_go_in_words() {
        let (mut clients, (tx, rx)) = (Clients::default(), mpsc::sync_channel::<String>(2));
        let me = clients.add(&json!({ "hello": 1 }), tx);
        for n in 0..4 { clients.broadcast(&json!({ "n": n })); }
        assert!(clients.is_empty());
        let mut out = Vec::new();
        pass_on(&rx, &mut out, &clients.behind, me);
        assert!(String::from_utf8(out).unwrap().ends_with("{\"relay\":{\"behind\":true}}\n"));
    }
}
