//! `panel ID`: the owner of an Antigravity task whose conversation an editor window runs in
//! Antigravity's own panel. Only the window can reach the hub that serves that panel, so the
//! window starts, sends to, stops and shows the conversation, and this process, which the window
//! starts after `start ID` and keeps for as long as it has the conversation, owns the task: it
//! adopts the ticket `start ID` left, holds the task's lock, prepares its folder, records which
//! conversation is the task's, follows Antigravity's own record of it, and passes on a stop the
//! user asks for. It never starts a provider's program. It talks to the window in JSON lines.
//!
//! What it does follows `Board.startInProviderPanelNow` and `pollProviderPanels` in
//! `src/board.ts` (about lines 12779-12797 and 12933-12970) from
//! r-spring/entomatical `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE
//! file): the launch brief put in front of the prompt when no hook can carry it, the conversation
//! recorded before the turn goes on (and the turn stopped by the window when it cannot be), a
//! waiting conversation needing the person, and a conversation that was cancelled, failed or is
//! no longer listed ending as interrupted. Changed from there: the code is new; the window, not
//! the board, asks the hub and says what it lists, one line at a time; the record is read from
//! where the last reading got to and never from a database; there is no settle time, for the
//! window says when the conversation ended; and a stop is asked of the window through the board.
use crate::board::{Board, Claim, Step, Task};
use crate::heard;
use crate::hooks::{self, Told};
use crate::session::{checkout, plain};
use crate::home;
use anyhow::{bail, ensure, Result};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::{mpsc::{self, RecvTimeoutError}, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// How often the board is looked at for a stop request while nothing comes from the window.
const EVERY: Duration = Duration::from_millis(500);
/// How long the window has to answer a stop before the attempt is ended without it.
const ANSWER: Duration = Duration::from_secs(15);
/// The longest line taken from the window.
const LONGEST: u64 = 1 << 20;

/// What `show ID` and the ready line say of a panel task's permission.
pub const MODE: &str = "Antigravity's panel takes no permission mode: the mode and approvals chosen in the panel apply";

/// What the timeline says when the window goes without saying the conversation ended.
pub const WENT: &str = "The editor window went away without saying how the conversation ended, so it may still be running in Antigravity's panel";
/// What the timeline says when the window did not answer a stop.
pub const UNANSWERED: &str = "The editor window did not answer the stop within 15 seconds, so the conversation may still be running in Antigravity's panel";

// One line to the window. A window that has gone is found out by its input closing.
fn say(line: &Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// The note put in front of a new conversation's first prompt: what any session of the board is
/// told at its start, and since a panel conversation does not carry the task's environment, a
/// request to name the task when it runs the board's command. That is cooperation: nothing makes
/// the session do it.
fn note(db: &Board, task: &Task) -> String {
    let project = task
        .isolated
        .then(|| plain(&db.project).to_string_lossy().replace('\\', "/"));
    let id = task.id;
    format!(
        "{} This conversation runs in Antigravity's panel, which does not tell the board's command \
         which task it is. Run each of that command's lines with the environment variable \
         ENTOMATICA_TASK set to {id} (in PowerShell  $env:ENTOMATICA_TASK='{id}';  before it, in sh  \
         ENTOMATICA_TASK={id}  before it), so that the board answers you as task #{id} and not as \
         the user.",
        hooks::brief(db, id, project.as_deref())
    )
}

// What the hub's own list says of the conversation, told as a hook's report is.
fn state_told(state: &str) -> Option<Told> {
    let mut told = match state {
        "waiting" => {
            let mut told = hooks::told("antigravity", &json!({ "hook_event_name": "PermissionRequest" }));
            let line = "Waiting for you in Antigravity's panel".to_owned();
            told.step = Some(Step { text: line.clone(), fold: None });
            told.line = Some(line);
            told
        }
        "running" => Told {
            attention: Some("working"),
            line: Some("Working in Antigravity's panel".to_owned()),
            ..Told::default()
        },
        "idle" => Told {
            attention: Some("idle"),
            ..Told::default()
        },
        _ => return None,
    };
    // Said by the window from the hub's list: it ends no turn and counts none for delivery.
    told.turn = None;
    told.stop = false;
    told.session = None;
    told.note = json!({ "event": "PanelState", "state": state, "panel": true }).to_string();
    Some(told)
}

/// How an attempt ends, by what the window said, with the word the last line gives for it and why.
enum End {
    /// The turn was cancelled: a stop the user asked for. Review.
    Stopped(String, &'static str),
    /// It failed, or the hub no longer lists it, or the window went: interrupted. Failed.
    Interrupted(String, &'static str),
    /// The person closed it: a session that ended in the usual way. Review.
    Closed(String),
}

/// Adopt the panel task `id`, which `start ID` set aside, and own it until the window says the
/// conversation ended or goes away. Returns 0 once the end is recorded.
pub fn run(db: &mut Board, id: u32) -> Result<u8> {
    home::require(db)?;
    let task = db.task(id)?;
    ensure!(
        task.provider == "antigravity",
        "Task #{id} runs on {}. Only an Antigravity task is opened this way: Claude Code's own panel opens a Claude task through entomatica-claude",
        if task.provider.is_empty() { "no provider" } else { task.provider.as_str() }
    );
    ensure!(
        task.place == "panel",
        "Task #{id} opens in {}, not in a panel. Change where it opens with  entomatica edit {id} --place panel",
        task.place
    );
    let Some(key) = db.ticket_for(id, "antigravity")? else {
        bail!(
            "Task #{id} is not waiting for an editor (it is {}). Set it aside for one with  entomatica start {id}",
            task.state
        );
    };
    // The key is kept in the user's own folder, so a ticket that arrived inside a repository
    // opens nothing.
    ensure!(
        home::key_take(&key, db, id)?,
        "Task #{id}'s start was not set aside by this user on this computer. Nothing was opened"
    );
    let claim = db.take(id, &key)?;
    // A stop the user asks for is looked for in the board.
    let _ = db.listens(&claim, "antigravity");
    // From here the task is this process's. Whatever stops the start is recorded on the task, so
    // that it is shown as failed and not as a session that went missing.
    let ready = (|| -> Result<(Task, PathBuf, String, Option<String>)> {
        let task = db.task(id)?;
        let cwd = plain(&checkout(&db.project, &claim)?);
        // A conversation the task carries on already has its prompt. A new one is given the
        // note and the prompt this attempt starts with, once. Leading Antigravity slash commands
        // (`/goal`, `/swarm`) must come before the launch note so Antigravity parses them.
        let (prompt, lead) = if task.session.is_empty() {
            let lead = note(db, &task);
            match db.prompt_once(id, claim.attempt)? {
                Some(prompt) => {
                    let body = prompt.trim();
                    let prefix = crate::provider::agy_mode_prefix_for(task.goal_mode, task.swarm_mode, body);
                    let full_lead = format!("{prefix}{lead}");
                    (format!("{full_lead}\n\n{body}"), Some(full_lead))
                }
                None => (String::new(), None),
            }
        } else {
            (String::new(), None)
        };
        Ok((task, cwd, prompt, lead))
    })();
    let (task, cwd, prompt, lead) = match ready {
        Ok(ready) => ready,
        Err(error) => {
            let _ = db.finished(&claim, None);
            return Err(error.context(format!("task #{id} could not start")));
        }
    };
    let text = |value: &str| (!value.is_empty()).then(|| value.to_owned());
    let is_orch = crate::models::is_antigravity_orchestrator(&task.model);
    let mut ready_obj = json!({
        "task": id,
        "attempt": claim.attempt,
        "title": task.title,
        "folder": cwd.to_string_lossy(),
        "project": plain(&db.project).to_string_lossy(),
        "worktree": task.isolated,
        "prompt": prompt,
        "model": text(&task.model),
        "effort": if is_orch { None } else { text(&task.effort) },
        "conversation": text(&task.session),
        "permission": task.permission,
        "permission_note": MODE,
        "goal_mode": task.goal_mode,
        "swarm_mode": task.swarm_mode,
    });
    if is_orch {
        if let Some(orch) = &task.agy_orchestrator {
            ready_obj["orchestrator"] = orch.clone();
        }
    }
    say(&json!({ "ready": ready_obj }));
    let end = converse(db, &claim, &task, &cwd, lead);
    let (code, how, why, said) = match &end {
        End::Stopped(why, how) => (None, *how, why.clone(), format!("stopped: {why}")),
        End::Interrupted(why, how) => (None, *how, why.clone(), format!("interrupted: {why}")),
        End::Closed(why) => (Some(0), "closed", why.clone(), format!("closed in Antigravity's panel: {why}")),
    };
    let mut stopped = db.stop_asked(id, claim.attempt).unwrap_or(false);
    if matches!(end, End::Stopped(..)) && !stopped {
        db.stopping(&claim)?;
        stopped = true;
    }
    // As for any session: one that ended as usual, or after a stop the user asked for, is for
    // review, and any other has failed.
    let state = if code == Some(0) || stopped { "review" } else { "failed" };
    db.ended(&claim, code, Some(&said))?;
    // The board now says the session is over, so give the task up at once.
    drop(claim);
    say(&json!({ "ended": { "state": state, "how": how, "why": why } }));
    Ok(0)
}

// The conversation with the window, until it ends. The follower, once there is one, has read the
// record its two last times when this returns.
fn converse(db: &mut Board, claim: &Claim, task: &Task, cwd: &std::path::Path, lead: Option<String>) -> End {
    let id = claim.id;
    let (to, lines) = mpsc::channel::<Option<String>>();
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut line = String::new();
            match io::Read::take(&mut input, LONGEST).read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if to.send(Some(line)).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = to.send(None);
    });
    let mut follower: Option<heard::Follower> = None;
    let hub: heard::Hub = Arc::new(Mutex::new(heard::HubState::Unknown));
    let mut recorded: Option<String> = None;
    let mut last_state: Option<String> = None;
    let mut asked: Option<Instant> = None;
    let mut lead = lead;
    let step = |db: &mut Board, text: &str| {
        let _ = db.stepped(id, claim.attempt, &Step { text: text.to_owned(), fold: None });
    };
    loop {
        // A stop the user asked for is passed to the window once, and waited for a while.
        if asked.is_none() && db.stop_asked(id, claim.attempt).unwrap_or(false) {
            asked = Some(Instant::now());
            say(&json!({ "ask": "stop" }));
        }
        if asked.is_some_and(|at| at.elapsed() >= ANSWER) {
            drop(follower.take());
            step(db, UNANSWERED);
            return End::Stopped(UNANSWERED.to_owned(), "unanswered");
        }
        let line = match lines.recv_timeout(EVERY) {
            Ok(Some(line)) => line,
            Err(RecvTimeoutError::Timeout) => continue,
            Ok(None) | Err(RecvTimeoutError::Disconnected) => {
                drop(follower.take());
                step(db, WENT);
                return End::Interrupted(WENT.to_owned(), "went");
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(said) = serde_json::from_str::<Value>(line.trim()) else {
            say(&json!({ "error": "A line that is not JSON was passed over" }));
            continue;
        };
        if let Some(conversation) = said.get("conversation") {
            let Some(conversation) = conversation.as_str().filter(|c| crate::agy::transcript(std::path::Path::new(""), c).is_some()) else {
                say(&json!({ "error": "A conversation is named by letters, digits, - and _" }));
                continue;
            };
            match &recorded {
                Some(known) if known == conversation => {
                    say(&json!({ "recorded": conversation }));
                    continue;
                }
                Some(known) => {
                    say(&json!({ "error": format!("This attempt's conversation is {known}. Another cannot be recorded for it") }));
                    continue;
                }
                None => {}
            }
            let carried = task.session == conversation;
            match db.own_conversation(id, claim.attempt, conversation) {
                Ok(true) => {}
                Ok(false) => {
                    say(&json!({ "error": format!("Conversation {conversation} is another task's own, or this attempt is over. It was not recorded") }));
                    continue;
                }
                Err(error) => {
                    say(&json!({ "error": format!("The board could not record the conversation: {error:#}") }));
                    continue;
                }
            }
            // A carried-on conversation's first prompt was read in an earlier attempt.
            follower = heard::Plan::panel(
                db,
                id,
                conversation,
                carried,
                cwd,
                if carried { None } else { lead.take() },
                Arc::clone(&hub),
            )
            .map(|plan| plan.follow(&db.project, id, claim.attempt));
            if let Err(error) = db.running(claim, std::process::id(), false) {
                eprintln!("Task #{id}: could not record the session as running. {error:#}");
            }
            if let Some(model) = said.get("model").and_then(Value::as_str).map(str::trim).filter(|m| !m.is_empty()) {
                step(db, &format!("Antigravity's panel runs {model}"));
            }
            recorded = Some(conversation.to_owned());
            say(&json!({ "recorded": conversation }));
        } else if let Some(state) = said.get("state").and_then(Value::as_str) {
            if last_state.as_deref() == Some(state) {
                continue;
            }
            let (Some(told), Some(next_hub)) = (state_told(state), match state {
                "idle" => Some(heard::HubState::Idle),
                "running" => Some(heard::HubState::Running),
                "waiting" => Some(heard::HubState::Waiting),
                _ => None,
            }) else {
                say(&json!({ "error": "A state is running, waiting or idle" }));
                continue;
            };
            let mut guard = hub.lock().unwrap_or_else(|e| e.into_inner());
            if db.hooked(id, claim.attempt, &told.hooked()).unwrap_or(false) {
                *guard = next_hub;
                last_state = Some(state.to_owned());
            }
            drop(guard);
        } else if let Some(how) = said.get("end").and_then(Value::as_str) {
            let why = said
                .get("why")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|why| !why.is_empty());
            let end = match how {
                "stopped" => End::Stopped(why.unwrap_or("the turn was cancelled").to_owned(), "stopped"),
                "failed" => End::Interrupted(why.unwrap_or("the turn failed").to_owned(), "failed"),
                "gone" => End::Interrupted(
                    why.unwrap_or("Antigravity's panel no longer lists the conversation").to_owned(),
                    "gone",
                ),
                "closed" => End::Closed(why.unwrap_or("the conversation was closed").to_owned()),
                _ => {
                    say(&json!({ "error": "An end is stopped, failed, gone or closed" }));
                    continue;
                }
            };
            // The record is read its two last times while the board still has the session.
            drop(follower.take());
            let text = match &end {
                End::Stopped(why, _) => format!("Stopped in Antigravity's panel: {why}"),
                End::Interrupted(why, _) => format!("Interrupted: {why}"),
                End::Closed(why) => format!("Closed in Antigravity's panel: {why}"),
            };
            step(db, &text);
            return end;
        } else {
            say(&json!({ "error": "A line names a conversation, a state or an end" }));
        }
    }
}
