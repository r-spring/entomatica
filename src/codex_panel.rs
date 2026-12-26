//! `panel ID` for a Codex task: the owner of a task whose conversation runs in Codex's own panel
//! (the `openai.chatgpt` extension's conversation editor) in one editor window. That window's
//! Codex server runs through `entomatica-codex` (`src/relay.rs`), and this process, which the
//! window starts after `start ID`, talks to the server through it: it starts the task's thread,
//! asks the window to open it, sends the prompt once the panel has the thread open, follows the
//! thread's turns and questions, and interrupts its turn when the user asks with `stop ID`. It
//! never answers an approval or a question: those are the person's, in the panel. It talks to the
//! window in JSON lines, as the owner of an Antigravity task does (`src/panel.rs`).
//!
//! What it does follows `Board.startNow`, `codexPanelActivity` and `openInCodex` in
//! `src/board.ts` (about lines 9968-10030, 10560-10700 and 11050-11080),
//! `startPanel`, `openPanel` and `interrupt` in `tools/codex-panel-bridge.cjs`
//! and `seen` in `src/codexRelay.ts`, from r-spring/entomatical
//! `development/entomatica` at `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee` (GNU GPL version 3, by
//! its LICENSE file): `thread/start`
//! with the task's folder, model, approval policy and sandbox, and its environment through
//! `shell_environment_policy.set`; the thread opened as `openai-codex://route/local/<thread>` with
//! `chatgpt.conversationEditor`; `turn/start` only once the extension's own traffic names the
//! thread, within 30 seconds, and never otherwise; 15 seconds for the extension's `initialize` to
//! be answered and 30 for each answer; a turn's state taken from `turn/started`,
//! `turn/completed`, the server's questions and `serverRequest/resolved`, by `threadId`; native
//! Goal mode state and budget updates (`thread/goal/updated`, `thread/goal/cleared`, F195) stored
//! in the task's `codex.goal` fact and surfaced to the window without auto-approving or hiding
//! turns; and a stop as `turn/interrupt` of the running turn. Changed from there: the code is new;
//! it runs as a process of the board, not inside the editor; the board's own brief goes as the
//! thread's developer instructions; the window, not the board, opens the conversation, when this
//! process asks it to; and a person's line typed from the card is a new turn only when none runs
//! and nothing waits for an answer.
use crate::board::{Board, Claim, Step, Task};
use crate::hooks::{self, Told};
use crate::session::{checkout, plain};
use crate::{home, models, provider, relay, wire};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

/// How often the board is looked at for a stop request.
const EVERY: Duration = Duration::from_millis(500);
/// How long the extension has for its own `initialize` to be answered by the server.
const INITIALIZED: Duration = Duration::from_secs(15);
/// How long the server has to answer a request.
const ANSWERED: Duration = Duration::from_secs(30);
/// How long the panel has to open the thread before its prompt is given up.
const OPENED: Duration = Duration::from_secs(30);
/// How long the server has to say that an interrupted turn has ended.
const STOPPED: Duration = Duration::from_secs(15);
/// The longest line taken from the window.
const LONGEST: usize = 1 << 20;
/// The longest line taken from the relay.
const RELAYED: usize = 64 << 20;
/// The editor that shows a Codex conversation.
pub const EDITOR: &str = "chatgpt.conversationEditor";
/// The task fact key holding structured native Codex Goal mode state & budget (F195).
pub const GOAL_FACT: &str = "codex.goal";

/// What the owner says when the window's Codex does not run through the relay.
pub const NO_RELAY: &str = "Codex's panel in this window does not run through entomatica-codex";
/// What the timeline says when the window did not open the thread in time.
pub const UNOPENED: &str = "Codex's panel did not open the conversation within 30 seconds, so its prompt was not sent";
/// What the timeline says when an interrupt was not confirmed.
pub const UNANSWERED: &str = "Codex did not confirm within 15 seconds that the turn was interrupted, so it may still be running in Codex's panel";

/// Refuse a Codex task in the panel that names a sign-in of its own: an editor window's Codex
/// has one sign-in, its own default. A named account whose folder is that default is accepted.
pub fn one_sign_in(provider: &str, place: &str, account: &str) -> Result<()> {
    if provider != "codex" || place != "panel" || account.trim().is_empty() {
        return Ok(());
    }
    let default = home::account(account.trim(), "codex").is_ok_and(|a| a.dir.is_empty());
    ensure!(
        default,
        "Codex's panel runs on the one Codex sign-in its editor window has, so a task in it cannot use the account {}. Clear the account with  --account \"\"  or open the task in a terminal with  --place held",
        account.trim()
    );
    Ok(())
}

/// What `show ID` and the ready line say of a Codex panel task's permission.
pub fn mode(permission: &str) -> String {
    match provider::codex_limits(permission) {
        Some((approval, sandbox, "auto_review")) => format!(
            "Codex's panel starts the conversation with approval policy {approval} and sandbox {sandbox}. Codex's own reviewer answers the approvals it judges safe, and you answer the rest and its questions in the panel"
        ),
        Some((approval, sandbox, _)) => format!(
            "Codex's panel starts the conversation with approval policy {approval} and sandbox {sandbox}. Approvals and questions are answered by you in the panel"
        ),
        None => "Codex's panel starts the conversation with its own approval and sandbox settings. Approvals and questions are answered by you in the panel".to_owned(),
    }
}

/// Where a Codex panel task runs, for `show ID`.
pub const RUNS_IN: &str = "Codex's own panel, in the editor window whose Codex runs through entomatica-codex";

fn say(line: &Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn forward(path: &std::path::Path) -> String {
    plain(path).to_string_lossy().replace('\\', "/")
}

fn request_id_key(id: &Value) -> Option<String> {
    match id {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

// How long the panel has to open a thread. A check may make it shorter.
fn opened() -> Duration {
    std::env::var("ENTOMATICA_CODEX_OPEN_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(OPENED, Duration::from_millis)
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
    to: wire::Pipe,
    heard: Receiver<Heard>,
    next: u64,
    /// The owner's requests not yet answered, by id: what each was.
    asked: HashMap<String, &'static str>,
    /// Answers that a step of the start waits for.
    answers: HashMap<String, std::result::Result<Value, String>>,
    ready: bool,
    thread: String,
    /// The extension's own traffic has named the thread: the panel has it open.
    seen: bool,
    turn: Option<String>,
    busy: bool,
    /// A turn has run in the thread, whoever asked for it, so Codex keeps the conversation.
    spoken: bool,
    questions: HashSet<String>,
    reply: String,
    /// The working state of the next turn was recorded with its prompt.
    announced: bool,
    /// A line from the card on its way, by the id of its request.
    sending: Option<(String, String)>,
    /// A turn asked for that Codex has not answered yet, by the id of its request, and since when.
    starting: Option<(String, Instant)>,
    interrupting: Option<Instant>,
    looked: Option<Instant>,
    /// The turn that ended last, so that a late answer does not start it again.
    done: Option<String>,
    /// Native Codex Goal mode state & budget last reported for this thread (F195).
    goal: Option<relay::GoalState>,
}

impl<'a> Owner<'a> {
    fn new(db: &'a mut Board, claim: &'a Claim, to: wire::Pipe, heard: Receiver<Heard>) -> Self {
        Owner {
            db,
            claim,
            to,
            heard,
            next: 0,
            asked: HashMap::new(),
            answers: HashMap::new(),
            ready: false,
            thread: String::new(),
            seen: false,
            turn: None,
            busy: false,
            spoken: false,
            questions: HashSet::new(),
            reply: String::new(),
            announced: false,
            sending: None,
            starting: None,
            interrupting: None,
            looked: None,
            done: None,
            goal: None,
        }
    }

    fn step_line(&mut self, text: &str) {
        let _ = self.db.stepped(self.claim.id, self.claim.attempt, &Step { text: text.to_owned(), fold: None });
    }

    fn record(&mut self, told: &Told) {
        let _ = self.db.hooked(self.claim.id, self.claim.attempt, &told.hooked());
    }

    fn working(&mut self) {
        self.record(&Told {
            attention: Some("working"),
            line: Some("Working in Codex's panel".to_owned()),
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
        let line = if method.contains("Approval") {
            "Waiting for your approval in Codex's panel"
        } else {
            "Asked you something in Codex's panel"
        };
        let mut told = hooks::told("codex", &json!({ "hook_event_name": "PermissionRequest" }));
        told.step = Some(Step { text: line.to_owned(), fold: None });
        told.line = Some(line.to_owned());
        told.session = None;
        told.turn = Some(false);
        told.stop = false;
        told.note = json!({ "event": "PanelState", "state": "waiting", "request": method, "panel": true }).to_string();
        self.record(&told);
    }

    fn event(&mut self, event: Value) {
        let mut told = hooks::told("codex", &event);
        told.session = None;
        told.note = {
            let mut note: Value = serde_json::from_str(&told.note).unwrap_or_else(|_| json!({}));
            note["panel"] = json!(true);
            note.to_string()
        };
        self.record(&told);
    }

    // Apply a native Goal mode state & budget snapshot for this thread (F195). Updates the
    // structured `codex.goal` fact and emits `{ "goal": ... }` to the window without ever
    // auto-approving pending questions or hiding turns.
    fn apply_goal(&mut self, goal: relay::GoalState) {
        if self.thread.is_empty() || goal.thread_id != self.thread {
            return;
        }
        if self.goal.as_ref() == Some(&goal) {
            return;
        }
        let status_changed = self.goal.as_ref().map(|g| g.status.as_str()) != Some(goal.status.as_str());
        let fact = goal.to_fact_json();
        self.goal = Some(goal.clone());
        let _ = self.db.set_fact(self.claim.id, GOAL_FACT, &fact.to_string());
        say(&json!({ "goal": fact }));
        if !self.questions.is_empty() {
            // A pending approval or user-input prompt in the panel always stays visible.
            return;
        }
        if self.busy {
            if status_changed {
                self.step_line(&goal.summary());
            }
            return;
        }
        self.goal_rest_attention(&goal, status_changed);
    }

    // Record between-turn attention for the current goal: active goals stay working between turns;
    // paused, blocked, stalled and limited goals need attention; completed goals rest idle.
    fn goal_rest_attention(&mut self, goal: &relay::GoalState, stepped: bool) {
        if !self.questions.is_empty() {
            return;
        }
        let summary = goal.summary();
        let attention = if goal.status == "active" {
            Some("working")
        } else if goal.needs_attention() {
            Some("asked")
        } else if goal.status == "complete" {
            Some("idle")
        } else {
            return;
        };
        let step = stepped.then(|| Step { text: summary.clone(), fold: None });
        self.record(&Told {
            attention,
            line: Some(summary),
            step,
            note: json!({
                "event": "PanelGoal",
                "status": goal.status,
                "tokensUsed": goal.tokens_used,
                "timeUsedSeconds": goal.time_used_seconds,
                "tokenBudget": goal.token_budget,
                "panel": true,
            })
            .to_string(),
            turn: None,
            stop: false,
            ..Told::default()
        });
    }

    // A goal action the window asked for that is not sent, said to the window.
    fn goal_refused(&self, why: &str) -> Option<End> {
        say(&json!({ "error": why }));
        None
    }

    // Clear the tracked Goal mode state for this thread when Codex clears it, including a stale
    // `codex.goal` fact carried over from before a window reload.
    fn clear_goal(&mut self) {
        let had_in_mem = self.goal.take().is_some();
        let had_in_db = !had_in_mem
            && self
                .db
                .fact(self.claim.id, GOAL_FACT)
                .ok()
                .flatten()
                .is_some_and(|raw| {
                    let trimmed = raw.trim();
                    !trimmed.is_empty() && trimmed != "null"
                });
        if !had_in_mem && !had_in_db {
            return;
        }
        let _ = self.db.set_fact(self.claim.id, GOAL_FACT, "null");
        say(&json!({ "goal": Value::Null }));
        let line = "Goal mode cleared in Codex's panel".to_owned();
        if !self.busy && self.questions.is_empty() {
            self.record(&Told {
                attention: Some("idle"),
                line: Some(line.clone()),
                step: Some(Step { text: line, fold: None }),
                note: json!({ "event": "PanelGoal", "status": Value::Null, "panel": true }).to_string(),
                turn: None,
                stop: false,
                ..Told::default()
            });
        } else {
            self.step_line(&line);
        }
    }

    // One request to the server, through the relay. Its id is marked as the board's own.
    fn ask(&mut self, method: &str, params: Value, what: &'static str) -> String {
        self.next += 1;
        let id = format!("{}{}-{}", relay::MARK, std::process::id(), self.next);
        let line = format!("{}\n", json!({ "id": id, "method": method, "params": params }));
        if self.to.write_all(line.as_bytes()).and_then(|()| self.to.flush()).is_err() {
            self.answers.insert(id.clone(), Err("the relay has gone".to_owned()));
        } else {
            self.asked.insert(id.clone(), what);
            if method == "turn/start" {
                self.starting = Some((id.clone(), Instant::now()));
            }
        }
        id
    }

    // The next thing heard, or a look at the board for a stop. Returns an end when the attempt
    // is over.
    fn step(&mut self, wait: Duration) -> Option<End> {
        let due = self.looked.is_none_or(|at| at.elapsed() >= EVERY);
        if self.interrupting.is_none() && due {
            self.looked = Some(Instant::now());
            if self.db.stop_asked(self.claim.id, self.claim.attempt).unwrap_or(false) {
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
            Err(RecvTimeoutError::Disconnected) | Ok(Heard::Window(None)) => Some(self.gone(true)),
            Ok(Heard::Relay(None)) => Some(self.gone(false)),
            Ok(Heard::Window(Some(line))) => self.window(&line),
            Ok(Heard::Relay(Some(message))) => self.relayed(message),
        }
    }

    // A stop interrupts the running turn only. A goal's state is changed solely by the person's own
    // Pause goal / Resume goal (as in the original app's panelAction "stop").
    fn stop(&mut self) -> Option<End> {
        if let (true, Some(turn)) = (self.busy, self.turn.clone()) {
            let thread = self.thread.clone();
            self.ask("turn/interrupt", json!({ "threadId": thread, "turnId": turn }), "interrupt");
            self.interrupting = Some(Instant::now());
            return None;
        }
        // A turn asked for is about to run. The next look interrupts it, once Codex has named it.
        let starting = self.starting.as_ref().map(|(_, at)| at.elapsed());
        if starting.is_some_and(|since| since < ANSWERED) {
            return None;
        }
        let why = if self.busy || starting.is_some() {
            "you asked with entomatica stop. Codex had not said which turn runs, so none could be interrupted: stop it in Codex's panel"
        } else {
            "you asked with entomatica stop. No turn was running, so nothing was interrupted"
        };
        self.step_line(&format!("Stopped: {why}"));
        Some(End::Stopped(why.to_owned(), "stopped"))
    }

    // The window or the relay went. Both go when the window closes or reloads, and the window's
    // Codex server goes with them, so no turn can still be running: one that was is cut off.
    fn gone(&mut self, window: bool) -> End {
        let (who, how) = if window {
            ("The editor window went away", "went")
        } else {
            ("Codex's server in the editor window went away", "gone")
        };
        if self.busy || !self.questions.is_empty() || self.starting.is_some() {
            let why = format!("{who} in the middle of a turn, so that turn was cut off");
            self.step_line(&format!("Interrupted: {why}"));
            End::Interrupted(why, how)
        } else {
            let why = format!("{who} while no turn was running. A new start carries the conversation on");
            self.step_line(&format!("Closed in Codex's panel: {why}"));
            End::Closed(why, how)
        }
    }

    fn window(&mut self, line: &str) -> Option<End> {
        if line.trim().is_empty() {
            return None;
        }
        let Ok(said) = serde_json::from_str::<Value>(line.trim()) else {
            say(&json!({ "error": "A line that is not JSON was passed over" }));
            return None;
        };
        if let Some(text) = said.get("send") {
            let Some(text) = text.as_str().map(str::trim).filter(|t| !t.is_empty()) else {
                say(&json!({ "error": "A line to send is text" }));
                return None;
            };
            let refused = if self.thread.is_empty() || !self.seen {
                Some("Codex's panel has not opened this task's conversation yet, so nothing was sent")
            } else if self.busy || self.sending.is_some() {
                Some("A turn is running in Codex's panel. Nothing was sent: send it when the turn is over, or type it in the panel")
            } else if !self.questions.is_empty() {
                Some("Codex's panel is waiting for your answer. Nothing was sent: answer it in the panel first")
            } else {
                None
            };
            if let Some(why) = refused {
                say(&json!({ "error": why }));
                return None;
            }
            let thread = self.thread.clone();
            let id = self.ask("turn/start", json!({ "threadId": thread, "input": [{ "type": "text", "text": text }] }), "send");
            if let Some(Err(why)) = self.answers.remove(&id) {
                say(&json!({ "error": format!("Nothing was sent: {why}") }));
                return None;
            }
            self.sending = Some((id, text.to_owned()));
            self.event(json!({ "hook_event_name": "UserPromptSubmit", "prompt": text }));
            self.announced = true;
            return None;
        }
        if let Some(action) = said.get("goal").and_then(Value::as_str) {
            if self.thread.is_empty() {
                say(&json!({ "error": "Codex's panel has not started this task's conversation yet" }));
                return None;
            }
            // The objective the window last showed, when it sends one: a goal that changed in
            // Codex meanwhile is not paused or resumed blind (as the original app's expectedObjective).
            let expected = said.get("objective").and_then(Value::as_str).map(str::trim).filter(|o| !o.is_empty());
            let changed = |goal: &relay::GoalState| expected.is_some_and(|o| o != goal.objective.trim());
            let (params, what) = match action {
                "get" => (json!({ "threadId": self.thread }), "read"),
                "pause" => match &self.goal {
                    Some(goal) if goal.status == "active" && !changed(goal) => {
                        (json!({ "threadId": self.thread, "status": "paused" }), "pause")
                    }
                    Some(goal) if changed(goal) => return self.goal_refused("The goal changed in Codex. Check the card before trying again"),
                    _ => return self.goal_refused("No active Codex goal to pause on this task"),
                },
                "resume" if !self.questions.is_empty() => {
                    return self.goal_refused("Codex's panel is waiting for your answer. Resolve it in the panel before resuming the goal");
                }
                "resume" => match &self.goal {
                    Some(goal) if goal.is_resumable() && !changed(goal) => {
                        (json!({ "threadId": self.thread, "status": "active" }), "resume")
                    }
                    Some(goal) if changed(goal) => return self.goal_refused("The goal changed in Codex. Check the card before trying again"),
                    _ => return self.goal_refused("This Codex goal is not paused, blocked or stalled"),
                },
                "set" if !self.questions.is_empty() => {
                    return self.goal_refused("Codex's panel is waiting for your answer. Resolve it in the panel first");
                }
                // Only the objective and status are ever sent: never a token budget.
                "set" => match expected {
                    Some(objective) => (json!({ "threadId": self.thread, "status": "active", "objective": objective }), "set"),
                    None => return self.goal_refused("Setting a goal requires non-empty objective text"),
                },
                _ => return self.goal_refused("A goal action is get, pause, resume or set"),
            };
            let (method, kind) = if what == "read" { ("thread/goal/get", "goal_get") } else { ("thread/goal/set", "goal_set") };
            let id = self.ask(method, params, kind);
            if let Some(Err(why)) = self.answers.remove(&id) {
                say(&json!({ "error": format!("Could not {what} the goal: {why}") }));
            }
            return None;
        }
        if let Some(how) = said.get("end").and_then(Value::as_str) {
            let why = said.get("why").and_then(Value::as_str).map(str::trim).filter(|w| !w.is_empty());
            let end = match how {
                "stopped" => End::Stopped(why.unwrap_or("the turn was cancelled").to_owned(), "stopped"),
                "failed" => End::Interrupted(why.unwrap_or("the turn failed").to_owned(), "failed"),
                "gone" => End::Interrupted(why.unwrap_or("Codex's panel no longer has the conversation").to_owned(), "gone"),
                "closed" => End::Closed(why.unwrap_or("the conversation was closed").to_owned(), "closed"),
                _ => {
                    say(&json!({ "error": "An end is stopped, failed, gone or closed" }));
                    return None;
                }
            };
            let text = match &end {
                End::Stopped(why, _) => format!("Stopped in Codex's panel: {why}"),
                End::Interrupted(why, _) => format!("Interrupted: {why}"),
                End::Closed(why, _) => format!("Closed in Codex's panel: {why}"),
            };
            self.step_line(&text);
            return Some(end);
        }
        say(&json!({ "error": "A line sends a prompt, manages a goal, or ends the attempt" }));
        None
    }

    fn relayed(&mut self, message: Value) -> Option<End> {
        if let Some(ready) = message["relay"]["ready"].as_bool() {
            self.ready = ready;
            return None;
        }
        if let Some(refused) = message.get("refused") {
            let id = refused["id"].as_str().unwrap_or_default().to_owned();
            let why = refused["why"].as_str().unwrap_or("refused by the relay").to_owned();
            return self.answered(&id, Err(why));
        }
        if let Some(thread) = message["extension"]["thread"].as_str() {
            if !self.thread.is_empty() && thread == self.thread {
                self.seen = true;
            }
            return None;
        }
        let server = &message["server"];
        if server.get("method").is_none() {
            let id = server["id"].as_str().unwrap_or_default().to_owned();
            let answer = match server.get("result") {
                Some(result) => Ok(result.clone()),
                None => Err(server["error"]["message"].as_str().unwrap_or("Codex refused it").to_owned()),
            };
            return self.answered(&id, answer);
        }
        let method = server["method"].as_str().unwrap_or_default();
        let params = &server["params"];
        let event_thread = params["threadId"]
            .as_str()
            .or_else(|| params["thread_id"].as_str())
            .or_else(|| params["goal"]["threadId"].as_str())
            .or_else(|| params["goal"]["thread_id"].as_str());
        if self.thread.is_empty() || event_thread != Some(self.thread.as_str()) {
            return None;
        }
        let asks = server.get("id").filter(|id| !id.is_null());
        match (method, asks) {
            ("thread/goal/updated" | "thread/goal/cleared", None) => {
                if let Some(event) = relay::extract_goal_event(server) {
                    match event {
                        relay::GoalEvent::Updated(goal) => self.apply_goal(goal),
                        relay::GoalEvent::Cleared { thread_id } if thread_id == self.thread => {
                            self.clear_goal();
                        }
                        relay::GoalEvent::Cleared { .. } => {}
                    }
                }
            }
            ("turn/started", None) => {
                self.turn = params["turn"]["id"].as_str().map(str::to_owned);
                self.busy = true;
                self.spoken = true;
                self.reply.clear();
                if !std::mem::take(&mut self.announced) {
                    self.working();
                }
            }
            ("serverRequest/resolved", None) => {
                let was = request_id_key(&params["requestId"])
                    .is_some_and(|key| self.questions.remove(&key));
                if was && self.questions.is_empty() {
                    if self.busy {
                        self.working();
                    } else if let Some(goal) = self
                        .goal
                        .clone()
                        .filter(|g| g.status == "active" || g.needs_attention() || g.status == "complete")
                    {
                        self.goal_rest_attention(&goal, false);
                    } else {
                        self.record(&Told {
                            attention: Some("idle"),
                            line: Some("Ready in Codex's panel".to_owned()),
                            note: json!({ "event": "PanelState", "state": "idle", "panel": true }).to_string(),
                            turn: None,
                            stop: false,
                            ..Told::default()
                        });
                    }
                }
            }
            ("item/completed", None) => {
                if params["item"]["type"] == "agentMessage" {
                    if let Some(text) = params["item"]["text"].as_str() {
                        self.reply = text.to_owned();
                    }
                }
            }
            ("turn/completed", None) => {
                let turn = &params["turn"];
                // The turn's own list of what it said, when it carries one, has the last word.
                if let Some(last) = turn["items"].as_array().and_then(|items| {
                    items.iter().rev().find(|i| i["type"] == "agentMessage").and_then(|i| i["text"].as_str())
                }) {
                    self.reply = last.to_owned();
                }
                self.busy = false;
                self.turn = None;
                self.done = turn["id"].as_str().map(str::to_owned);
                self.questions.clear();
                self.announced = false;
                match turn["status"].as_str().unwrap_or_default() {
                    "completed" => {
                        let reply = std::mem::take(&mut self.reply);
                        self.event(json!({ "hook_event_name": "Stop", "last_assistant_message": reply }));
                        if self.interrupting.is_none() {
                            if let Some(goal) = self.goal.clone() {
                                if goal.status == "active" || goal.needs_attention() {
                                    self.goal_rest_attention(&goal, false);
                                }
                            }
                        }
                    }
                    "failed" => {
                        let error = turn["error"]["message"].as_str().unwrap_or("Codex did not say why").to_owned();
                        self.event(json!({ "hook_event_name": "StopFailure", "error": error, "last_assistant_message": self.reply }));
                    }
                    _ => self.event(json!({ "hook_event_name": "Interrupt" })),
                }
                if self.interrupting.is_some() {
                    let why = "you asked with entomatica stop, and Codex interrupted the turn";
                    self.step_line(&format!("Stopped: {why}"));
                    return Some(End::Stopped(why.to_owned(), "stopped"));
                }
            }
            ("thread/closed", None) => {
                let why = "Codex closed the conversation";
                self.step_line(&format!("Closed in Codex's panel: {why}"));
                return Some(End::Closed(why.to_owned(), "closed"));
            }
            (_, Some(id)) => {
                let question = method.ends_with("/requestApproval")
                    || matches!(
                        method,
                        "item/tool/requestUserInput"
                            | "item/tool/requestOptionPicker"
                            | "item/tool/requestSetupCodexContextPicker"
                            | "item/plan/requestImplementation"
                            | "mcpServer/elicitation/request"
                            | "execCommandApproval"
                            | "applyPatchApproval"
                    );
                if question {
                    if let Some(key) = request_id_key(id) {
                        if self.questions.insert(key) {
                            self.waiting(method);
                        }
                    }
                }
            }
            _ => {}
        }
        None
    }

    // The answer to a `turn/start`: the turn runs, unless the server has already said it ended.
    fn running(&mut self, result: &Value) {
        if let Some(turn) = result["turn"]["id"].as_str() {
            if self.done.as_deref() != Some(turn) {
                self.turn = Some(turn.to_owned());
                self.busy = true;
            }
        }
    }

    fn answered(&mut self, id: &str, answer: std::result::Result<Value, String>) -> Option<End> {
        let Some(what) = self.asked.remove(id) else {
            return None;
        };
        if self.starting.as_ref().is_some_and(|(turn, _)| turn == id) {
            self.starting = None;
        }
        match what {
            "send" => {
                let Some((sent, text)) = self.sending.take() else { return None };
                if sent != id {
                    self.sending = Some((sent, text));
                    return None;
                }
                match answer {
                    Ok(result) => {
                        self.running(&result);
                        say(&json!({ "sent": { "turn": result["turn"]["id"] } }));
                    }
                    Err(why) => {
                        self.announced = false;
                        self.event(json!({ "hook_event_name": "Interrupt" }));
                        say(&json!({ "error": format!("Codex did not take the line: {why}") }));
                    }
                }
            }
            "interrupt" => {
                if let Err(why) = answer {
                    self.step_line(&format!("Codex did not interrupt the turn: {why}"));
                }
            }
            "goal_get" | "goal_set" => match answer {
                Ok(result) => match relay::extract_goal_result(&self.thread, &result) {
                    Some(Some(goal)) => self.apply_goal(goal),
                    Some(None) => self.clear_goal(),
                    None => {
                        if what == "goal_set" {
                            say(&json!({ "error": "Codex did not confirm this task's goal state" }));
                        }
                    }
                },
                Err(why) => {
                    say(&json!({ "error": format!("Codex refused the goal request: {why}") }));
                }
            },
            _ => {
                self.answers.insert(id.to_owned(), answer);
            }
        }
        None
    }

    // Wait until `done` holds, the time is up (Ok(false)), or the attempt ends.
    fn until(&mut self, within: Duration, done: impl Fn(&Self) -> bool) -> std::result::Result<bool, End> {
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

    // A request a step of the start waits for: its result, or why there is none.
    fn answer(&mut self, method: &str, params: Value) -> std::result::Result<Value, std::result::Result<String, End>> {
        let id = self.ask(method, params, "start");
        match self.until(ANSWERED, |o| o.answers.contains_key(&id)) {
            Err(end) => Err(Err(end)),
            Ok(false) => Err(Ok(format!("Codex did not answer {method} within 30 seconds"))),
            Ok(true) => self.answers.remove(&id).unwrap_or_else(|| Err(String::new())).map_err(|why| Ok(format!("Codex refused {method}: {why}"))),
        }
    }
}

// The opening of an attempt: what the window is told first, and what is asked of the server.
struct Opening {
    task: Task,
    folder: String,
    model: String,
    prompt: Option<String>,
}

/// Adopt the Codex panel task `id`, which `start ID` set aside, for the editor window whose
/// extension host is process `window`, and own it until the attempt ends. Returns 0 once the end
/// is recorded.
pub fn run(db: &mut Board, id: u32, window: Option<u32>) -> Result<u8> {
    home::require(db)?;
    let task = db.task(id)?;
    ensure!(
        task.place == "panel",
        "Task #{id} opens in {}, not in a panel. Change where it opens with  entomatica edit {id} --place panel",
        task.place
    );
    one_sign_in(&task.provider, &task.place, &task.account)?;
    let Some(key) = db.ticket_for(id, "codex")? else {
        bail!(
            "Task #{id} is not waiting for an editor (it is {}). Set it aside for one with  entomatica start {id}",
            task.state
        );
    };
    let window = window.with_context(|| {
        format!("Name the editor window with  entomatica panel {id} --window PID,  where PID is the process id of its extension host")
    })?;
    // Before anything is taken: with no relay in this window, the task stays waiting.
    let link = relay::connect(window).map_err(|why| {
        anyhow::anyhow!(
            "{NO_RELAY} ({why:#}). Connect Codex's panel to Entomatica, reload this window so that Codex starts again through entomatica-codex, then open task #{id} again. If no editor opens it within two minutes, it returns to Queued"
        )
    })?;
    ensure!(
        home::key_take(&key, db, id)?,
        "Task #{id}'s start was not set aside by this user on this computer. Nothing was opened"
    );
    let claim = db.take(id, &key)?;
    let _ = db.listens(&claim, "codex");
    let opening = (|| -> Result<Opening> {
        let mut task = db.task(id)?;
        let folder = forward(&checkout(&db.project, &claim)?);
        task.attempt = claim.attempt;
        let allow_unlisted = db.fact(id, "allow_unlisted")?.as_deref() == Some("1");
        let (model, note) = models::started_checked(db, &task, allow_unlisted)?;
        if let Some(note) = note {
            eprintln!("{note}");
        }
        // A new thread is given the attempt's prompt. A thread the task carries on is given one
        // only when this attempt has a prompt of its own (`continue ID`).
        let own = !db.opening(id, claim.attempt, "")?.trim().is_empty();
        let prompt = if task.session.is_empty() || own {
            db.prompt_once(id, claim.attempt)?.map(|p| p.trim().to_owned())
        } else {
            None
        };
        Ok(Opening { task, folder, model, prompt })
    })();
    let opening = match opening {
        Ok(opening) => opening,
        Err(error) => {
            let _ = db.finished(&claim, None);
            return Err(error.context(format!("task #{id} could not start")));
        }
    };
    let text = |value: &str| (!value.is_empty()).then(|| value.to_owned());
    let task = &opening.task;
    say(&json!({
        "ready": {
            "task": id,
            "attempt": claim.attempt,
            "title": task.title,
            "folder": opening.folder,
            "project": forward(&db.project),
            "worktree": task.isolated,
            "prompt": opening.prompt.clone().unwrap_or_default(),
            "model": text(&opening.model),
            "effort": text(&task.effort),
            "conversation": text(&task.session),
            "permission": task.permission,
            "permission_note": mode(&task.permission),
            "goal_mode": task.goal_mode,
            "window": window,
        }
    }));
    let (to_owner, heard) = mpsc::channel::<Heard>();
    {
        let to_owner = to_owner.clone();
        thread::spawn(move || {
            let mut input = io::stdin().lock();
            loop {
                match relay::read_line_bounded(&mut input, LONGEST) {
                    relay::LineRead::Eof => break,
                    relay::LineRead::TooLong => {
                        say(&json!({ "error": "A line from the window was too long and was skipped" }));
                        continue;
                    }
                    relay::LineRead::BadUtf8 => {
                        say(&json!({ "error": "A line from the window was not valid UTF-8 and was skipped" }));
                        continue;
                    }
                    relay::LineRead::Line(line) => {
                        if to_owner.send(Heard::Window(Some(line))).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = to_owner.send(Heard::Window(None));
        });
    }
    let wire::Link { recv, send } = link;
    thread::spawn(move || {
        let mut recv = recv;
        loop {
            match relay::read_line_bounded(&mut recv, RELAYED) {
                relay::LineRead::Eof => break,
                relay::LineRead::TooLong | relay::LineRead::BadUtf8 => continue,
                relay::LineRead::Line(line) => {
                    let Ok(message) = serde_json::from_str::<Value>(line.trim()) else { continue };
                    if to_owner.send(Heard::Relay(Some(message))).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = to_owner.send(Heard::Relay(None));
    });
    say(&own(db, claim, &opening, send, heard)?);
    Ok(0)
}

// Own the attempt until it ends, and record how. Returns the last line the window is told.
fn own(db: &mut Board, claim: Claim, opening: &Opening, to: wire::Pipe, heard: Receiver<Heard>) -> Result<Value> {
    let id = claim.id;
    let fresh = opening.task.session.is_empty();
    let mut sent = false;
    let end = {
        let mut owner = Owner::new(db, &claim, to, heard);
        let end = begin(&mut owner, opening, &mut sent).unwrap_or_else(|end| end);
        sent |= owner.spoken;
        end
    };
    let (code, how, why, said) = match &end {
        End::Stopped(why, how) => (None, *how, why.clone(), format!("stopped: {why}")),
        End::Interrupted(why, how) => (None, *how, why.clone(), format!("interrupted: {why}")),
        End::Closed(why, how) => (Some(0), *how, why.clone(), format!("closed in Codex's panel: {why}")),
    };
    let mut stopped = db.stop_asked(id, claim.attempt).unwrap_or(false);
    if matches!(end, End::Stopped(..)) && !stopped {
        db.stopping(&claim)?;
        stopped = true;
    }
    let state = if code == Some(0) || stopped { "review" } else { "failed" };
    db.ended(&claim, code, Some(&said))?;
    // A thread made for this attempt that was never given a prompt is not carried on.
    if fresh && !sent {
        let thread = db.task(id)?.session;
        if !thread.is_empty() {
            db.set_session(id, "")?;
        }
    }
    drop(claim);
    Ok(json!({ "ended": { "state": state, "how": how, "why": why } }))
}

// The start, in its order, then the conversation until it ends. A turn nobody can see is never
// started: the prompt goes only once the extension's own traffic has named the thread.
fn begin(owner: &mut Owner, opening: &Opening, sent: &mut bool) -> std::result::Result<End, End> {
    let task = &opening.task;
    let (id, attempt) = (owner.claim.id, owner.claim.attempt);
    let fail = |owner: &mut Owner, why: String, how: &'static str| {
        owner.step_line(&format!("Interrupted: {why}"));
        End::Interrupted(why, how)
    };
    // The extension's own `initialize` answered: before it, nothing is added to its server.
    if !owner.until(INITIALIZED, |o| o.ready)? {
        return Err(fail(owner, "Codex's panel in this window did not start its server within 15 seconds, so nothing was sent".to_owned(), "unready"));
    }
    if task.session.is_empty() {
        let mut params = Map::new();
        params.insert("cwd".into(), json!(opening.folder));
        if !opening.model.is_empty() {
            params.insert("model".into(), json!(opening.model));
        }
        if let Some((approval, sandbox, reviewer)) = provider::codex_limits(&task.permission) {
            params.insert("approvalPolicy".into(), json!(approval));
            params.insert("sandbox".into(), json!(sandbox));
            params.insert("approvalsReviewer".into(), json!(reviewer));
        }
        let project = task.isolated.then(|| forward(&owner.db.project));
        params.insert("developerInstructions".into(), json!(hooks::brief(owner.db, id, project.as_deref())));
        // The commands the conversation runs carry the task, as a terminal session's do.
        let identity: Map<String, Value> = provider::identity(owner.db, id, attempt)
            .into_iter()
            .map(|(name, value)| (name, json!(value)))
            .collect();
        params.insert("config".into(), json!({ "shell_environment_policy.set": identity }));
        let started = match owner.answer("thread/start", Value::Object(params)) {
            Ok(started) => started,
            Err(Ok(why)) => return Err(fail(owner, why, "refused")),
            Err(Err(end)) => return Err(end),
        };
        let Some(thread) = started["thread"]["id"].as_str().filter(|t| !t.is_empty()) else {
            return Err(fail(owner, "Codex did not name the thread it started".to_owned(), "refused"));
        };
        owner.thread = thread.to_owned();
    } else {
        owner.thread = task.session.clone();
    }
    let thread = owner.thread.clone();
    match owner.db.own_conversation(id, attempt, &thread) {
        Ok(true) => {}
        Ok(false) => return Err(fail(owner, format!("Codex's thread {thread} is another task's own, or this attempt is over"), "refused")),
        Err(error) => return Err(fail(owner, format!("the board could not record the thread: {error:#}"), "refused")),
    }
    if let Err(error) = owner.db.running(owner.claim, std::process::id(), false) {
        eprintln!("Task #{id}: could not record the session as running. {error:#}");
    }
    if task.named && task.session.is_empty() {
        owner.ask("thread/name/set", json!({ "threadId": thread, "name": task.title }), "name");
    }
    // When carrying on a conversation that already recorded native Goal mode state, query its
    // latest snapshot from Codex once the server is initialized.
    if !task.session.is_empty() {
        let had_goal = owner
            .db
            .fact(id, GOAL_FACT)
            .ok()
            .flatten()
            .is_some_and(|raw| raw.trim() != "null" && !raw.trim().is_empty());
        if had_goal {
            owner.ask("thread/goal/get", json!({ "threadId": thread }), "goal_get");
        }
    }
    say(&json!({
        "open": {
            "uri": format!("openai-codex://route/local/{thread}"),
            "editor": EDITOR,
            "thread": thread,
        }
    }));
    if let Some(prompt) = &opening.prompt {
        if !owner.until(opened(), |o| o.seen)? {
            return Err(fail(owner, UNOPENED.to_owned(), "unopened"));
        }
        let mut params = json!({ "threadId": thread, "input": [{ "type": "text", "text": prompt }] });
        if !task.effort.is_empty() {
            params["effort"] = json!(task.effort);
        }
        owner.event(json!({ "hook_event_name": "UserPromptSubmit", "prompt": prompt }));
        owner.announced = true;
        match owner.answer("turn/start", params) {
            Ok(result) => {
                *sent = true;
                owner.running(&result);
                if task.goal_mode && task.session.is_empty() {
                    let trimmed = prompt.trim();
                    if !trimmed.is_empty() {
                        let objective = if trimmed.chars().count() <= 4000 {
                            trimmed.to_owned()
                        } else {
                            "Complete the entire task in the first user message, respecting all its constraints and completion criteria.".to_owned()
                        };
                        owner.ask(
                            "thread/goal/set",
                            json!({ "threadId": thread, "status": "active", "objective": objective }),
                            "goal_set",
                        );
                    }
                }
            }
            Err(Ok(why)) => {
                owner.event(json!({ "hook_event_name": "Interrupt" }));
                return Err(fail(owner, why, "refused"));
            }
            Err(Err(end)) => return Err(end),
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
mod tests {
    use super::*;
    use crate::board::Fields;
    use interprocess::local_socket::{prelude::*, GenericNamespaced, Stream};
    use std::io::BufRead;
    use std::sync::mpsc::Sender;

    const WAIT: Duration = Duration::from_secs(20);

    // The relay's end of the pipe and the window, both played by the test.
    struct Far {
        asked: Receiver<Value>,
        tell: Sender<Heard>,
    }

    impl Far {
        // The next request the owner made of the server.
        fn next(&self, method: &str) -> Value {
            let asked = self.asked.recv_timeout(WAIT).unwrap_or_else(|_| panic!("the owner never asked for {method}"));
            assert_eq!(asked["method"], method, "{asked}");
            asked
        }

        fn relay(&self, message: Value) {
            let _ = self.tell.send(Heard::Relay(Some(message)));
        }

        fn server(&self, message: Value) {
            self.relay(json!({ "server": message }));
        }

        fn answer(&self, to: &Value, result: Value) {
            self.server(json!({ "id": to["id"], "result": result }));
        }

        // The start of a new conversation, up to where the panel has it open.
        fn begin(&self) {
            self.relay(json!({ "relay": { "ready": true } }));
            self.answer(&self.next("thread/start"), json!({ "thread": { "id": "thread-1" } }));
            self.relay(json!({ "extension": { "method": "thread/resume", "thread": "thread-1" } }));
        }

        fn turn(&self, method: &str, id: &str, status: &str) {
            self.server(json!({ "method": method, "params": { "threadId": "thread-1", "turn": { "id": id, "status": status, "items": [] } } }));
        }
    }

    // A board of its own with one Codex panel task that has just been taken for an attempt.
    fn attempt(prompt: &str, check: impl FnOnce(&mut Board, Claim, Opening, wire::Pipe, Far, Receiver<Heard>)) {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let project = root.join("repo");
        std::fs::create_dir_all(&project).unwrap();
        let before = std::env::var_os("ENTOMATICA_HOME");
        std::env::set_var("ENTOMATICA_HOME", root.join("home"));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Board::init(&project, 2).unwrap();
            let mut db = Board::open(&project).unwrap();
            let text = |value: &str| Some(value.to_owned());
            let fields = Fields { provider: text("codex"), place: text("panel"), prompt: text(prompt), ..Fields::default() };
            let id = db.add(Some("Shed"), false, false, &fields).unwrap();
            let claim = db.claim(Some(id)).unwrap();
            db.listens(&claim, "codex").unwrap();
            let task = db.task(id).unwrap();
            let prompt = db.prompt_once(id, claim.attempt).unwrap();
            let opening = Opening { task, folder: forward(&project), model: String::new(), prompt };
            let endpoint = wire::endpoint().unwrap();
            let listener = wire::listen(&endpoint).unwrap();
            let near = Stream::connect(endpoint.name.as_str().to_ns_name::<GenericNamespaced>().unwrap()).unwrap();
            let far = wire::Link::new(listener.accept().unwrap());
            let (note, asked) = mpsc::channel();
            thread::spawn(move || {
                for line in far.recv.lines().map_while(std::result::Result::ok) {
                    if note.send(serde_json::from_str(&line).unwrap()).is_err() {
                        break;
                    }
                }
            });
            let (tell, heard) = mpsc::channel();
            check(&mut db, claim, opening, wire::Link::new(near).send, Far { asked, tell }, heard);
        }));
        match before {
            Some(home) => std::env::set_var("ENTOMATICA_HOME", home),
            None => std::env::remove_var("ENTOMATICA_HOME"),
        }
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    // Own an attempt to its end while `play` plays the relay and the window. Returns the last line
    // and the conversation the task keeps.
    fn owned(prompt: &str, play: impl FnOnce(Far) + Send + 'static) -> (Value, String) {
        let mut kept = (Value::Null, String::new());
        attempt(prompt, |db, claim, opening, to, far, heard| {
            let id = claim.id;
            let playing = thread::spawn(move || play(far));
            let ended = own(db, claim, &opening, to, heard).unwrap();
            playing.join().unwrap();
            kept = (ended["ended"].clone(), db.task(id).unwrap().session);
        });
        kept
    }

    #[test]
    fn a_conversation_the_person_typed_in_stays_the_tasks_own() {
        // Opened with no prompt of its own: the person types the first message in the panel.
        let (ended, session) = owned("", |far| {
            far.begin();
            far.turn("turn/started", "turn-1", "inProgress");
            far.turn("turn/completed", "turn-1", "completed");
            let _ = far.tell.send(Heard::Window(None));
        });
        assert_eq!(ended["state"], "review", "{ended}");
        assert_eq!(session, "thread-1");
        // One nobody said anything in was never kept by Codex, and cannot be carried on.
        let (ended, session) = owned("", |far| {
            far.begin();
            let _ = far.tell.send(Heard::Window(None));
        });
        assert_eq!(ended["state"], "review", "{ended}");
        assert_eq!(session, "");
    }

    #[test]
    fn a_conversation_opened_again_waits_for_the_user_once_its_panel_has_it() {
        attempt("", |db, claim, mut opening, to, far, heard| {
            let (id, project) = (claim.id, db.project.clone());
            db.set_session(id, "thread-1").unwrap();
            opening.task = db.task(id).unwrap();
            let playing = thread::spawn(move || {
                let mut board = Board::open(&project).unwrap();
                let mut told = |test: &dyn Fn(&Task) -> bool| {
                    let until = Instant::now() + WAIT;
                    while !test(&board.task(id).unwrap()) && Instant::now() < until {
                        thread::sleep(Duration::from_millis(20));
                    }
                    board.task(id).unwrap().attention
                };
                far.relay(json!({ "relay": { "ready": true } }));
                let before = told(&|t| t.state == "running");
                far.relay(json!({ "extension": { "method": "thread/resume", "thread": "thread-1" } }));
                let after = told(&|t| !t.attention.is_empty());
                let _ = far.tell.send(Heard::Window(None));
                (before, after)
            });
            own(db, claim, &opening, to, heard).unwrap();
            assert_eq!(playing.join().unwrap(), (String::new(), "idle".to_owned()));
        });
    }

    #[test]
    fn a_window_that_goes_as_the_prompt_is_sent_cuts_the_turn_off() {
        let (ended, _) = owned("Build it", |far| {
            far.begin();
            far.next("turn/start");
            let _ = far.tell.send(Heard::Window(None));
        });
        assert_eq!((&ended["state"], &ended["how"]), (&json!("failed"), &json!("went")), "{ended}");
    }

    #[test]
    fn a_stop_that_meets_a_turn_on_its_way_interrupts_it() {
        attempt("", |db, claim, _, to, far, heard| {
            let mut owner = Owner { thread: "thread-1".to_owned(), seen: true, ..Owner::new(db, &claim, to, heard) };
            assert!(owner.window(r#"{"send":"Paint it"}"#).is_none());
            let sent = far.next("turn/start");
            // Codex has not said yet which turn this is.
            if let Some(End::Stopped(why, _)) = owner.stop() {
                panic!("the turn runs on after a stop that said: {why}");
            }
            owner.relayed(json!({ "server": { "id": sent["id"], "result": { "turn": { "id": "turn-1" } } } }));
            assert!(owner.stop().is_none());
            assert_eq!(far.next("turn/interrupt")["params"], json!({ "threadId": "thread-1", "turnId": "turn-1" }));
            let end = owner.relayed(json!({ "server": { "method": "turn/completed", "params": {
                "threadId": "thread-1", "turn": { "id": "turn-1", "status": "interrupted", "items": [] } } } }));
            assert!(matches!(end, Some(End::Stopped(_, "stopped"))));
        });
    }
}
