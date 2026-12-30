//! `panel ID`: Antigravity panel owner plus shared `PanelHost` and `RelayOwner<D: PanelDriver>`
//! infrastructure reused by `src/codex_panel.rs` and `src/grok_panel.rs`.
//!
//! Antigravity panel behaviour follows `Board.startInProviderPanelNow` and `pollProviderPanels`
//! in `src/board.ts` (lines 12779-12797 and 12933-12970) from `r-spring/entomatical`
//! `development/entomatica` at `1a7e7f0` (GNU GPL v3, by its LICENSE file): launch brief prefixing,
//! recording the conversation id before turns proceed, hub waiting/running/idle state mapping, and
//! interrupted endings on cancel/failure/disappearance. Changes: new Rust code speaking JSON lines
//! with the window, streaming transcripts incrementally, and factoring shared panel/relay-owner host.
use crate::board::{Board, Claim, Step, Task};
use crate::hooks::{self, Told};
use crate::relay::{self, LineRead};
use crate::session::{checkout, plain};
use crate::util::path as upath;
use crate::{heard, home, wire};
use anyhow::{bail, ensure, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub(crate) const EVERY: Duration = Duration::from_millis(500);
pub(crate) const INITIALIZED: Duration = Duration::from_secs(15);
pub(crate) const ANSWERED: Duration = Duration::from_secs(30);
pub(crate) const OPENED: Duration = Duration::from_secs(30);
pub(crate) const STOPPED: Duration = Duration::from_secs(15);
pub(crate) const LONGEST: usize = 1 << 20;
pub(crate) const RELAYED: usize = 64 << 20;

pub const MODE: &str = "Antigravity's panel takes no permission mode: the mode and approvals chosen in the panel apply";
pub const WENT: &str = "The editor window went away without saying how the conversation ended, so it may still be running in Antigravity's panel";
pub const UNANSWERED: &str = "The editor window did not answer the stop within 15 seconds, so the conversation may still be running in Antigravity's panel";

pub(crate) type Out = Arc<Mutex<Box<dyn Write + Send>>>;
pub(crate) fn stdout_out() -> Out { Arc::new(Mutex::new(Box::new(io::stdout()))) }
pub(crate) fn emit(out: &Out, line: &Value) { if let Ok(mut w) = out.lock() { let _ = writeln!(w, "{line}"); let _ = w.flush(); } }
pub(crate) fn forward(path: &Path) -> String { upath::forward(&plain(path)) }
pub(crate) fn request_id_key(id: &Value) -> Option<String> {
    match id { Value::String(s) if !s.is_empty() => Some(s.clone()), Value::Number(n) => Some(n.to_string()), _ => None }
}
pub(crate) fn opened_timeout(env_var: &str) -> Duration {
    std::env::var(env_var).ok().and_then(|ms| ms.parse().ok()).map_or(OPENED, Duration::from_millis)
}

pub(crate) fn brief_note(db: &Board, task: &Task, panel_label: &str) -> String {
    let project = task.isolated.then(|| forward(&db.project));
    let id = task.id;
    format!(
        "{} This conversation runs in {panel_label}, which does not tell the board's command \
         which task it is. Run each of that command's lines with the environment variable \
         ENTOMATICA_TASK set to {id} (in PowerShell  $env:ENTOMATICA_TASK='{id}';  before it, in sh  \
         ENTOMATICA_TASK={id}  before it), so that the board answers you as task #{id} and not as \
         the user.",
        hooks::brief(db, id, project.as_deref())
    )
}

pub(crate) enum PanelEnd { Stopped(String, &'static str), Interrupted(String, &'static str), Closed(String, &'static str), Detached(String, bool) }

pub(crate) fn existing_cwd(db: &Board, task: &Task) -> std::path::PathBuf {
    if task.isolated {
        let wt = crate::session::folder(&db.project, task.id);
        if wt.is_dir() { return plain(&wt); }
    }
    plain(&db.project)
}
pub(crate) enum Heard { Window(Option<String>), Relay(Option<Value>) }

pub(crate) fn validate_ticket(db: &mut Board, id: u32, provider: &str, check: impl FnOnce(&Task) -> Result<()>) -> Result<(Task, String)> {
    home::require(db)?;
    let task = db.task(id)?;
    check(&task)?;
    ensure!(task.place == "panel", "Task #{id} opens in {}, not in a panel. Change where it opens with  entomatica edit {id} --place panel", task.place);
    let Some(key) = db.ticket_for(id, provider)? else {
        bail!("Task #{id} is not waiting for an editor (it is {}). Set it aside for one with  entomatica start {id}", task.state);
    };
    Ok((task, key))
}

pub(crate) fn prepend_brief_preserving_slash(prefix: &str, lead: &str, body: &str) -> (String, String) {
    let mut rest = body.trim_start();
    let mut user_cmds: Vec<&str> = Vec::new();
    while rest.starts_with('/') {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        user_cmds.push(&rest[..end]);
        let after = &rest[end..];
        if after.starts_with(['\r', '\n']) {
            rest = after.trim_start();
            break;
        }
        rest = after.trim_start_matches([' ', '\t']);
    }
    let mut cmd_prefix = prefix.to_owned();
    for cmd in user_cmds {
        if !cmd_prefix.is_empty() && !cmd_prefix.ends_with(' ') { cmd_prefix.push(' '); }
        cmd_prefix.push_str(cmd);
        cmd_prefix.push(' ');
    }
    if rest.is_empty() && !cmd_prefix.is_empty() {
        let trimmed_cmd = cmd_prefix.trim_end();
        (format!("{trimmed_cmd}\n\n{lead}"), trimmed_cmd.to_owned())
    } else {
        let full_lead = format!("{cmd_prefix}{lead}");
        (format!("{full_lead}\n\n{rest}"), full_lead)
    }
}

pub(crate) fn adopt_task<T>(db: &mut Board, id: u32, key: &str, provider: &str, prep: impl FnOnce(&mut Board, &Claim) -> Result<T>) -> Result<(Claim, T)> {
    ensure!(crate::wrap::key_matches(key, db, id)?, "Task #{id}'s start was not set aside by this user on this computer. Nothing was opened");
    let claim = db.take(id, key)?;
    if !home::key_take(key, db, id).unwrap_or(false) {
        let _ = db.finished(&claim, None);
        bail!("Task #{id}'s start was not set aside by this user on this computer. Nothing was opened");
    }
    let _ = db.listens(&claim, provider);
    match prep(db, &claim) {
        Ok(data) => Ok((claim, data)),
        Err(err) => { let _ = db.finished(&claim, None); Err(err.context(format!("task #{id} could not start"))) }
    }
}

pub(crate) fn relay_prompt(db: &mut Board, id: u32, attempt: u32, session: &str) -> Result<Option<String>> {
    let own = !db.opening(id, attempt, "")?.trim().is_empty();
    Ok(if session.is_empty() || own { db.prompt_once(id, attempt)?.map(|p| p.trim().to_owned()) } else { None })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_ready(out: &Out, claim: &Claim, task: &Task, folder: &str, project: &str, prompt: &str, model: &str, note: &str, window: Option<u32>) {
    let opt = |s: &str| (!s.is_empty()).then(|| s.to_owned());
    let is_orch = task.provider == "antigravity" && crate::models::is_antigravity_orchestrator(model);
    let mut body = json!({
        "task": claim.id, "attempt": claim.attempt, "title": task.title, "folder": folder, "project": project,
        "worktree": task.isolated, "prompt": prompt, "model": opt(model),
        "effort": if is_orch { None } else { opt(&task.effort) },
        "conversation": opt(&task.session), "permission": task.permission, "permission_note": note,
    });
    if task.provider == "antigravity" {
        body["goal_mode"] = json!(task.goal_mode);
        body["swarm_mode"] = json!(task.swarm_mode);
        if is_orch {
            if let Some(orch) = &task.agy_orchestrator { body["orchestrator"] = orch.clone(); }
        }
    } else if task.provider == "codex" {
        body["goal_mode"] = json!(task.goal_mode);
    }
    if let Some(pid) = window { body["window"] = json!(pid); }
    emit(out, &json!({ "ready": body }));
}

pub(crate) fn finalize_end(db: &mut Board, claim: Claim, end: PanelEnd, panel_label: &str, clear_unused_fresh: bool) -> Result<Value> {
    if let PanelEnd::Detached(why, busy) = end {
        db.detached(&claim, busy, &why)?;
        drop(claim);
        return Ok(json!({ "ended": { "state": "detached", "how": "detached", "why": why } }));
    }
    let id = claim.id;
    let (code, how, why, said) = match &end {
        PanelEnd::Stopped(w, h) => (None, *h, w.clone(), format!("stopped: {w}")),
        PanelEnd::Interrupted(w, h) => (None, *h, w.clone(), format!("interrupted: {w}")),
        PanelEnd::Closed(w, h) => (Some(0), *h, w.clone(), format!("closed in {panel_label}: {w}")),
        PanelEnd::Detached(..) => unreachable!(),
    };
    let mut stopped = db.stop_asked(id, claim.attempt).unwrap_or(false);
    if matches!(end, PanelEnd::Stopped(..)) && !stopped { db.stopping(&claim)?; stopped = true; }
    let state = if code == Some(0) || stopped { "review" } else { "failed" };
    db.ended(&claim, code, Some(&said))?;
    if clear_unused_fresh && !db.task(id)?.session.is_empty() { db.set_session(id, "")?; }
    drop(claim);
    Ok(json!({ "ended": { "state": state, "how": how, "why": why } }))
}

pub(crate) fn parse_window_end(said: &Value, panel_label: &str, gone_default: &str, out: &Out) -> Option<(PanelEnd, String)> {
    let how = said.get("end")?.as_str()?;
    let why = said.get("why").and_then(Value::as_str).map(str::trim).filter(|w| !w.is_empty());
    let end = match how {
        "stopped" => PanelEnd::Stopped(why.unwrap_or("the turn was cancelled").to_owned(), "stopped"),
        "failed" => PanelEnd::Interrupted(why.unwrap_or("the turn failed").to_owned(), "failed"),
        "gone" => PanelEnd::Interrupted(why.unwrap_or(gone_default).to_owned(), "gone"),
        "closed" => PanelEnd::Closed(why.unwrap_or("the conversation was closed").to_owned(), "closed"),
        _ => { emit(out, &json!({ "error": "An end is stopped, failed, gone or closed" })); return None; }
    };
    let text = match &end {
        PanelEnd::Stopped(w, _) => format!("Stopped in {panel_label}: {w}"),
        PanelEnd::Interrupted(w, _) => format!("Interrupted: {w}"),
        PanelEnd::Closed(w, _) => format!("Closed in {panel_label}: {w}"),
        PanelEnd::Detached(w, _) => format!("Detached in {panel_label}: {w}"),
    };
    Some((end, text))
}

/// Bounded window line reader: cleanly drains >1 MiB lines to `\n` without splitting frames.
pub(crate) fn spawn_window_reader(input: impl Read + Send + 'static, out: Out, to: Sender<Heard>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(input);
        loop {
            match relay::read_line_bounded(&mut reader, LONGEST) {
                LineRead::Eof => break,
                LineRead::TooLong => emit(&out, &json!({ "error": "A line from the window was too long and was skipped" })),
                LineRead::BadUtf8 => emit(&out, &json!({ "error": "A line from the window was not valid UTF-8 and was skipped" })),
                LineRead::Line(l) => if to.send(Heard::Window(Some(l))).is_err() { return; },
            }
        }
        let _ = to.send(Heard::Window(None));
    });
}

pub(crate) fn spawn_panel_readers(link: wire::Link, input: impl Read + Send + 'static, out: Out) -> (wire::Pipe, Receiver<Heard>) {
    let (to_owner, heard) = mpsc::channel::<Heard>();
    spawn_window_reader(input, out, to_owner.clone());
    let wire::Link { mut recv, send } = link;
    thread::spawn(move || {
        loop {
            match relay::read_line_bounded(&mut recv, RELAYED) {
                LineRead::Eof => break,
                LineRead::TooLong | LineRead::BadUtf8 => continue,
                LineRead::Line(l) => if let Ok(m) = serde_json::from_str::<Value>(l.trim()) {
                    if to_owner.send(Heard::Relay(Some(m))).is_err() { return; }
                }
            }
        }
        let _ = to_owner.send(Heard::Relay(None));
    });
    (send, heard)
}

fn stamp_panel_note(note: &str) -> String {
    match note.trim_end().strip_suffix('}') {
        Some(p) if p.trim() == "{" => r#"{"panel":true}"#.to_owned(),
        Some(p) => format!("{p},\"panel\":true}}"),
        None => r#"{"panel":true}"#.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Shared RelayOwner<D: PanelDriver> (Codex and Grok panel owners)
// ---------------------------------------------------------------------------

use crate::procs;

pub(crate) trait PanelDriver: Sized {
    const PROVIDER: &'static str;
    const DISPLAY_NAME: &'static str;
    const PANEL_NAME: &'static str;
    const SERVER_LABEL: &'static str;
    const UNANSWERED: &'static str;
    const GONE_DEFAULT: &'static str;

    fn has_inflight(owner: &RelayOwner<'_, Self>) -> bool;
    fn on_asked(_owner: &mut RelayOwner<'_, Self>, _id: &str, _method: &str) {}
    fn on_stop(owner: &mut RelayOwner<'_, Self>) -> Option<PanelEnd>;
    fn on_window_send(owner: &mut RelayOwner<'_, Self>, text: &str) -> Option<PanelEnd>;
    fn on_window_other(owner: &mut RelayOwner<'_, Self>, said: &Value) -> Option<PanelEnd>;
    fn on_relay_hello(_owner: &mut RelayOwner<'_, Self>, _relay: &Value) {}
    fn on_other_relay(_owner: &mut RelayOwner<'_, Self>, _msg: &Value) -> Option<PanelEnd> { None }
    fn on_extension(owner: &mut RelayOwner<'_, Self>, ext: &Value) -> Option<PanelEnd>;
    fn on_refused(owner: &mut RelayOwner<'_, Self>, id: &str, why: String) -> Option<PanelEnd>;
    fn on_response(owner: &mut RelayOwner<'_, Self>, id: &str, ans: std::result::Result<Value, String>, env: &Value) -> Option<PanelEnd>;
    fn on_server_event(owner: &mut RelayOwner<'_, Self>, method: &str, params: &Value, ask_id: Option<&Value>, server: &Value) -> Option<PanelEnd>;
}

pub(crate) struct RelayOwner<'a, D: PanelDriver> {
    pub db: &'a mut Board, pub claim: &'a Claim, pub to: wire::Pipe, pub out: Out, pub heard: Receiver<Heard>,
    pub next: u64, pub asked: HashMap<String, &'static str>, pub answers: HashMap<String, std::result::Result<Value, String>>,
    pub ready: bool, pub seen: bool, pub busy: bool, pub questions: HashSet<String>, pub reply: String,
    pub announced: bool, pub interrupting: Option<Instant>, pub looked: Option<Instant>, pub server_pid: u32, pub driver: D,
    watching: Option<procs::Watching>, conversation: String,
}

impl<'a, D: PanelDriver> RelayOwner<'a, D> {
    pub(crate) fn new(db: &'a mut Board, claim: &'a Claim, to: wire::Pipe, out: Out, heard: Receiver<Heard>, driver: D) -> Self {
        Self {
            db, claim, to, out, heard, next: 0, asked: HashMap::new(), answers: HashMap::new(),
            ready: false, seen: false, busy: false, questions: HashSet::new(), reply: String::new(),
            announced: false, interrupting: None, looked: None, server_pid: std::process::id(), driver,
            watching: None, conversation: String::new(),
        }
    }
    pub(crate) fn with_server_pid(mut self, pid: u32) -> Self { self.server_pid = pid; self }
    pub(crate) fn emit(&self, line: &Value) { emit(&self.out, line); }
    pub(crate) fn step_line(&mut self, text: &str) { let _ = self.db.stepped(self.claim.id, self.claim.attempt, &Step { text: text.to_owned(), fold: None }); }
    pub(crate) fn record(&mut self, told: &Told) { let _ = self.db.hooked(self.claim.id, self.claim.attempt, &told.hooked()); }
    pub(crate) fn working(&mut self) {
        self.record(&Told {
            attention: Some("working"), line: Some(format!("Working in {}", D::PANEL_NAME)),
            note: json!({ "event": "PanelState", "state": "running", "panel": true }).to_string(),
            turn: Some(false), ..Told::default()
        });
    }
    pub(crate) fn idle_ready(&mut self) {
        self.record(&Told {
            attention: Some("idle"), line: Some(format!("Ready in {}", D::PANEL_NAME)),
            note: json!({ "event": "PanelState", "state": "idle", "panel": true }).to_string(),
            turn: None, stop: false, ..Told::default()
        });
    }
    pub(crate) fn waiting(&mut self, method: &str, line: &str) {
        let mut told = hooks::told(D::PROVIDER, &json!({ "hook_event_name": "PermissionRequest" }));
        told.step = Some(Step { text: line.to_owned(), fold: None });
        told.line = Some(line.to_owned());
        told.session = None; told.turn = Some(false); told.stop = false;
        told.note = json!({ "event": "PanelState", "state": "waiting", "request": method, "panel": true }).to_string();
        self.record(&told);
    }
    pub(crate) fn event(&mut self, event: Value) {
        let name = event.get("hook_event_name").and_then(Value::as_str).unwrap_or_default().to_owned();
        let mut told = hooks::told(D::PROVIDER, &event);
        told.session = None;
        told.note = stamp_panel_note(&told.note);
        if self.db.hooked(self.claim.id, self.claim.attempt, &told.hooked()).unwrap_or(false) {
            let _ = hooks::after_ingested(self.db, D::PROVIDER, self.claim.id, &name, &told);
        }
    }
    pub(crate) fn next_id(&mut self) -> String { self.next += 1; format!("{}{}-{}", relay::MARK, std::process::id(), self.next) }
    pub(crate) fn send_line(&mut self, value: &Value) -> bool {
        let line = format!("{value}\n");
        self.to.write_all(line.as_bytes()).and_then(|()| self.to.flush()).is_ok()
    }
    pub(crate) fn ask(&mut self, method: &str, params: Value, what: &'static str) -> String {
        let id = self.next_id();
        if !self.send_line(&json!({ "id": id, "method": method, "params": params })) {
            self.answers.insert(id.clone(), Err("the relay has gone".to_owned()));
        } else {
            self.asked.insert(id.clone(), what);
            D::on_asked(self, &id, method);
        }
        id
    }
    pub(crate) fn fail(&mut self, why: String, how: &'static str) -> PanelEnd { self.step_line(&format!("Interrupted: {why}")); PanelEnd::Interrupted(why, how) }
    pub(crate) fn stop_immediate(&mut self, why: &str) -> PanelEnd { self.step_line(&format!("Stopped: {why}")); PanelEnd::Stopped(why.to_owned(), "stopped") }
    pub(crate) fn wait_ready(&mut self) -> std::result::Result<(), PanelEnd> {
        if !self.until(INITIALIZED, |o| o.ready)? {
            return Err(self.fail(format!("{} in this window did not start its server within 15 seconds, so nothing was sent", D::PANEL_NAME), "unready"));
        }
        Ok(())
    }
    pub(crate) fn check_can_send(&self, has_conv: bool, inflight: bool) -> bool {
        let refused = if !has_conv || !self.seen {
            Some(format!("{} has not opened this task's conversation yet, so nothing was sent", D::PANEL_NAME))
        } else if self.busy || inflight {
            Some(format!("A turn is running in {}. Nothing was sent: send it when the turn is over, or type it in the panel", D::PANEL_NAME))
        } else if !self.questions.is_empty() {
            Some(format!("{} is waiting for your answer. Nothing was sent: answer it in the panel first", D::PANEL_NAME))
        } else { None };
        if let Some(why) = refused { self.emit(&json!({ "error": why })); false } else { true }
    }
    pub(crate) fn bind_conversation(&mut self, conv: &str, noun: &str) -> std::result::Result<(), PanelEnd> {
        let (id, attempt) = (self.claim.id, self.claim.attempt);
        match self.db.own_conversation(id, attempt, conv) {
            Ok(true) => {}
            Ok(false) => return Err(self.fail(format!("{}'s {noun} {conv} is another task's own, or this attempt is over", D::DISPLAY_NAME), "refused")),
            Err(e) => return Err(self.fail(format!("the board could not record the {noun}: {e:#}"), "refused")),
        }
        let owner_pid = std::process::id();
        if let Err(e) = self.db.running(self.claim, owner_pid, false) { eprintln!("Task #{id}: could not record the session as running. {e:#}"); }
        crate::session::record_pid_start(self.db, id, attempt, owner_pid);
        conv.clone_into(&mut self.conversation);
        if self.server_pid != owner_pid {
            let server_info = json!({ "pid": self.server_pid, "start": crate::program::process_start(self.server_pid) }).to_string();
            let _ = self.db.set_fact(id, "panel.server", &server_info);
            if self.watching.is_none() { self.watching = procs::watch(self.db, id, attempt, self.server_pid, true); }
        }
        Ok(())
    }
    pub(crate) fn run_reopen_loop(&mut self, mut waits: bool, every: Duration) -> PanelEnd {
        loop {
            if waits && self.seen {
                waits = false;
                self.emit(&json!({ "seen": true }));
                self.record(&Told {
                    reopened: true,
                    note: json!({ "event": "PanelState", "state": "idle", "panel": true }).to_string(),
                    ..Told::default()
                });
            }
            if let Some(end) = self.step(every) { return end; }
        }
    }
    pub(crate) fn gone(&mut self, window: bool) -> PanelEnd {
        let (who, how) = if window { ("The editor window went away".into(), "went") }
            else { (format!("{} in the editor window went away", D::SERVER_LABEL), "gone") };
        if self.busy || !self.questions.is_empty() || D::has_inflight(self) {
            let why = format!("{who} in the middle of a turn, so that turn was cut off");
            self.step_line(&format!("Interrupted: {why}"));
            PanelEnd::Interrupted(why, how)
        } else {
            let why = format!("{who} while no turn was running. A new start carries the conversation on");
            self.step_line(&format!("Closed in {}: {why}", D::PANEL_NAME));
            PanelEnd::Closed(why, how)
        }
    }
    pub(crate) fn window(&mut self, line: &str) -> Option<PanelEnd> {
        let trimmed = line.trim();
        if trimmed.is_empty() { return None; }
        let Ok(said) = serde_json::from_str::<Value>(trimmed) else {
            self.emit(&json!({ "error": "A line that is not JSON was passed over" }));
            return None;
        };
        if said.get("detach").and_then(Value::as_bool) == Some(true) {
            let why = said.get("why").and_then(Value::as_str).map(str::trim).filter(|w| !w.is_empty()).unwrap_or("Editor window reloading").to_owned();
            let busy = self.busy || !self.questions.is_empty() || D::has_inflight(self);
            return Some(PanelEnd::Detached(why, busy));
        }
        if let Some(val) = said.get("send") {
            let Some(text) = val.as_str().map(str::trim).filter(|t| !t.is_empty()) else {
                self.emit(&json!({ "error": "A line to send is text" }));
                return None;
            };
            return D::on_window_send(self, text);
        }
        if said.get("end").and_then(Value::as_str).is_some() {
            let (end, text) = parse_window_end(&said, D::PANEL_NAME, D::GONE_DEFAULT, &self.out)?;
            self.step_line(&text);
            return Some(end);
        }
        D::on_window_other(self, &said)
    }
    pub(crate) fn relayed(&mut self, message: Value) -> Option<PanelEnd> {
        if let Some(r) = message.get("relay") {
            if r["behind"] == true { return Some(self.gone(false)); }
            if let Some(ready) = r["ready"].as_bool() { self.ready = ready; }
            D::on_relay_hello(self, r);
            return None;
        }
        if let Some(refused) = message.get("refused") {
            let id = refused["id"].as_str().unwrap_or_default().to_owned();
            let why = refused["why"].as_str().unwrap_or("refused by the relay").to_owned();
            return D::on_refused(self, &id, why);
        }
        if let Some(ext) = message.get("extension") { return D::on_extension(self, ext); }
        if let Some(server) = message.get("server") {
            if server.get("method").is_none() {
                let id = request_id_key(&server["id"]).unwrap_or_default();
                let ans = server.get("result").cloned().ok_or_else(|| {
                    server["error"]["message"].as_str().map_or_else(|| format!("{} refused it", D::DISPLAY_NAME), str::to_owned)
                });
                return D::on_response(self, &id, ans, &message);
            }
            let method = server["method"].as_str().unwrap_or_default();
            let params = &server["params"];
            // Only what this conversation asked for is its own: the server runs others too.
            let asks = method == "item/started" || method.ends_with("requestApproval") || params["update"]["sessionUpdate"].as_str().is_some_and(|u| u.starts_with("tool_call"));
            if let Some(w) = self.watching.as_ref().filter(|_| asks && !self.conversation.is_empty() && ["threadId", "sessionId"].iter().any(|k| params[*k] == self.conversation.as_str())) {
                let mut asked = Vec::new();
                procs::commands_in(params, &mut asked);
                for command in asked { w.asked(&command); }
            }
            return D::on_server_event(self, method, &server["params"], server.get("id").filter(|v| !v.is_null()), server);
        }
        D::on_other_relay(self, &message)
    }
    pub(crate) fn step(&mut self, wait: Duration) -> Option<PanelEnd> {
        if self.interrupting.is_none() && self.looked.is_none_or(|at| at.elapsed() >= EVERY) {
            self.looked = Some(Instant::now());
            if self.db.stop_asked(self.claim.id, self.claim.attempt).unwrap_or(false) {
                if let Some(end) = D::on_stop(self) { return Some(end); }
            }
        }
        if self.interrupting.is_some_and(|at| at.elapsed() >= STOPPED) {
            self.step_line(D::UNANSWERED);
            return Some(PanelEnd::Stopped(D::UNANSWERED.to_owned(), "unanswered"));
        }
        match self.heard.recv_timeout(wait.min(EVERY)) {
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) | Ok(Heard::Window(None)) => Some(self.gone(true)),
            Ok(Heard::Relay(None)) => Some(self.gone(false)),
            Ok(Heard::Window(Some(line))) => self.window(&line),
            Ok(Heard::Relay(Some(msg))) => self.relayed(msg),
        }
    }
    pub(crate) fn until(&mut self, within: Duration, done: impl Fn(&Self) -> bool) -> std::result::Result<bool, PanelEnd> {
        let deadline = Instant::now() + within;
        loop {
            if done(self) { return Ok(true); }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { return Ok(false); }
            if let Some(end) = self.step(left) { return Err(end); }
        }
    }
    pub(crate) fn answer(&mut self, method: &str, params: Value) -> std::result::Result<Value, std::result::Result<String, PanelEnd>> {
        let id = self.ask(method, params, "start");
        match self.until(ANSWERED, |o| o.answers.contains_key(&id)) {
            Err(end) => Err(Err(end)),
            Ok(false) => Err(Ok(format!("{} did not answer {method} within 30 seconds", D::DISPLAY_NAME))),
            Ok(true) => self.answers.remove(&id).unwrap_or_else(|| Err(String::new()))
                .map_err(|why| Ok(format!("{} refused {method}: {why}", D::DISPLAY_NAME))),
        }
    }
    #[allow(dead_code)]
    pub(crate) fn run_loop(&mut self) -> PanelEnd { loop { if let Some(end) = self.step(EVERY) { return end; } } }
}

// ---------------------------------------------------------------------------
// Antigravity panel owner (`panel ID`)
// ---------------------------------------------------------------------------

fn state_told(state: &str) -> Option<(Told, heard::HubState)> {
    let (mut told, hub) = match state {
        "waiting" => {
            let mut t = hooks::told("antigravity", &json!({ "hook_event_name": "PermissionRequest" }));
            let line = "Waiting for you in Antigravity's panel".to_owned();
            t.step = Some(Step { text: line.clone(), fold: None }); t.line = Some(line);
            (t, heard::HubState::Waiting)
        }
        "running" => (Told { attention: Some("working"), line: Some("Working in Antigravity's panel".into()), ..Told::default() }, heard::HubState::Running),
        "idle" => (Told { attention: Some("idle"), ..Told::default() }, heard::HubState::Idle),
        _ => return None,
    };
    told.turn = None; told.stop = false; told.session = None;
    told.note = json!({ "event": "PanelState", "state": state, "panel": true }).to_string();
    Some((told, hub))
}

pub fn run(db: &mut Board, id: u32) -> Result<u8> {
    let (_, key) = validate_ticket(db, id, "antigravity", |task| {
        ensure!(
            task.provider == "antigravity",
            "Task #{id} runs on {}. Only an Antigravity task is opened this way: Claude Code's own panel opens a Claude task through entomatica-claude",
            if task.provider.is_empty() { "no provider" } else { task.provider.as_str() }
        );
        Ok(())
    })?;
    let (claim, (task, cwd, prompt, lead)) = adopt_task(db, id, &key, "antigravity", |db, claim| {
        let (task, cwd) = (db.task(id)?, plain(&checkout(&db.project, claim)?));
        let (prompt, lead) = if task.session.is_empty() {
            let lead = brief_note(db, &task, "Antigravity's panel");
            match db.prompt_once(id, claim.attempt)? {
                Some(p) => {
                    let body = p.trim();
                    let prefix = crate::provider::agy_mode_prefix_for(task.goal_mode, task.swarm_mode, body);
                    let (composed, full_lead) = prepend_brief_preserving_slash(&prefix, &lead, body);
                    (composed, Some(full_lead))
                }
                None => (String::new(), None),
            }
        } else { (String::new(), None) };
        Ok((task, cwd, prompt, lead))
    })?;
    let out = stdout_out();
    emit_ready(&out, &claim, &task, &cwd.to_string_lossy(), &plain(&db.project).to_string_lossy(), &prompt, &task.model, MODE, None);
    let mut worked = false;
    let end = converse(db, &claim, &task, &cwd, lead, &out, &mut worked);
    let unused = task.session.is_empty() && !worked && never_begun(&end, !prompt.is_empty());
    emit(&out, &finalize_end(db, claim, end, "Antigravity's panel", unused)?);
    Ok(0)
}

pub fn run_attach(db: &mut Board, id: u32) -> Result<u8> {
    home::require(db)?;
    let (claim, _same_attempt) = db.attach_panel(id, "antigravity")?;
    let _ = db.listens(&claim, "antigravity");
    let task = db.task(id)?;
    let cwd = existing_cwd(db, &task);
    let out = stdout_out();
    emit_ready(&out, &claim, &task, &cwd.to_string_lossy(), &plain(&db.project).to_string_lossy(), "", &task.model, MODE, None);
    let mut worked = false;
    let end = converse(db, &claim, &task, &cwd, None, &out, &mut worked);
    emit(&out, &finalize_end(db, claim, end, "Antigravity's panel", false)?);
    Ok(0)
}

/// Whether a new conversation that never worked was given nothing, so that the next start makes another and sends the
/// prompt. One whose window went away without a word may have its prompt, and is kept.
fn never_begun(end: &PanelEnd, prompted: bool) -> bool {
    match end {
        PanelEnd::Interrupted(_, "failed") => true,
        PanelEnd::Stopped(_, "stopped") | PanelEnd::Interrupted(_, "gone") => prompted,
        _ => false,
    }
}

fn converse(db: &mut Board, claim: &Claim, task: &Task, cwd: &Path, mut lead: Option<String>, out: &Out, worked: &mut bool) -> PanelEnd {
    let id = claim.id;
    let (to, lines) = mpsc::channel::<Heard>();
    spawn_window_reader(io::stdin(), Arc::clone(out), to);
    let (mut follower, hub) = (None::<heard::Follower>, Arc::new(Mutex::new(heard::HubState::Unknown)));
    let (mut recorded, mut last_state, mut asked) = (None::<String>, None::<String>, None::<Instant>);
    let step = |db: &mut Board, text: &str| { let _ = db.stepped(id, claim.attempt, &Step { text: text.to_owned(), fold: None }); };
    loop {
        if asked.is_none() && db.stop_asked(id, claim.attempt).unwrap_or(false) { asked = Some(Instant::now()); emit(out, &json!({ "ask": "stop" })); }
        if asked.is_some_and(|at| at.elapsed() >= STOPPED) { drop(follower.take()); step(db, UNANSWERED); return PanelEnd::Stopped(UNANSWERED.into(), "unanswered"); }
        let line = match lines.recv_timeout(EVERY) {
            Ok(Heard::Window(Some(l))) => l,
            Err(RecvTimeoutError::Timeout) => continue,
            _ => { drop(follower.take()); step(db, WENT); return PanelEnd::Interrupted(WENT.into(), "went"); }
        };
        if line.trim().is_empty() { continue; }
        let Ok(said) = serde_json::from_str::<Value>(line.trim()) else { emit(out, &json!({ "error": "A line that is not JSON was passed over" })); continue; };
        if let Some(conv) = said.get("conversation") {
            let Some(conv) = conv.as_str().filter(|c| crate::agy::transcript(Path::new(""), c).is_some()) else {
                emit(out, &json!({ "error": "A conversation is named by letters, digits, - and _" })); continue;
            };
            match &recorded {
                Some(k) if k == conv => { emit(out, &json!({ "recorded": conv })); continue; }
                Some(k) => { emit(out, &json!({ "error": format!("This attempt's conversation is {k}. Another cannot be recorded for it") })); continue; }
                None => {}
            }
            match db.own_conversation(id, claim.attempt, conv) {
                Ok(true) => {}
                Ok(false) => { emit(out, &json!({ "error": format!("Conversation {conv} is another task's own, or this attempt is over. It was not recorded") })); continue; }
                Err(e) => { emit(out, &json!({ "error": format!("The board could not record the conversation: {e:#}") })); continue; }
            }
            let carried = task.session == conv;
            follower = heard::Plan::panel(db, id, conv, carried, cwd, (!carried).then(|| lead.take()).flatten(), Arc::clone(&hub))
                .map(|plan| plan.follow(&db.project, id, claim.attempt));
            if let Err(e) = db.running(claim, std::process::id(), false) { eprintln!("Task #{id}: could not record the session as running. {e:#}"); }
            crate::session::record_pid_start(db, id, claim.attempt, std::process::id());
            if let Some(m) = said.get("model").and_then(Value::as_str).map(str::trim).filter(|m| !m.is_empty()) { step(db, &format!("Antigravity's panel runs {m}")); }
            recorded = Some(conv.to_owned());
            emit(out, &json!({ "recorded": conv }));
        } else if let Some(state) = said.get("state").and_then(Value::as_str) {
            if last_state.as_deref() == Some(state) { continue; }
            let Some((told, next_hub)) = state_told(state) else { emit(out, &json!({ "error": "A state is running, waiting or idle" })); continue; };
            *worked |= state != "idle";
            let mut guard = hub.lock().unwrap_or_else(|e| e.into_inner());
            if db.hooked(id, claim.attempt, &told.hooked()).unwrap_or(false) { *guard = next_hub; last_state = Some(state.to_owned()); }
        } else if said.get("detach").and_then(Value::as_bool) == Some(true) {
            let why = said.get("why").and_then(Value::as_str).map(str::trim).filter(|w| !w.is_empty()).unwrap_or("Editor window reloading").to_owned();
            let busy = last_state.as_deref().is_some_and(|s| s != "idle");
            drop(follower.take());
            return PanelEnd::Detached(why, busy);
        } else if said.get("end").and_then(Value::as_str).is_some() {
            if let Some((end, text)) = parse_window_end(&said, "Antigravity's panel", "Antigravity's panel no longer lists the conversation", out) {
                drop(follower.take()); step(db, &text); return end;
            }
        } else { emit(out, &json!({ "error": "A line names a conversation, a state or an end" })); }
    }
}

#[cfg(test)]
pub(crate) fn mock_pair() -> (wire::Link, wire::Link) {
    use interprocess::local_socket::{prelude::*, GenericNamespaced, Stream};
    let ep = wire::endpoint().unwrap();
    let listener = wire::listen(&ep).unwrap();
    let client = Stream::connect(ep.name.as_str().to_ns_name::<GenericNamespaced>().unwrap()).unwrap();
    (wire::Link::new(client), wire::Link::new(listener.accept().unwrap()))
}
