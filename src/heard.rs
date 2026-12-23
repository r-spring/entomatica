//! An Antigravity session tells the board nothing itself, so the board reads what the program
//! records of the conversation. The process that owns the session does the reading, on a short
//! interval, for exactly as long as the session lasts, and reports what it read through the same
//! door the hooks of other providers use. No board transaction is open while the record is read,
//! and the board is written only when the record said something new.
//!
//! A new conversation is followed when it is the one conversation in the store whose first
//! prompt is the one the board sent, recorded from just before the start until a little after
//! the first such conversation appeared, that no task has as its own, while no other Antigravity
//! task of the board was given the same prompt. It becomes the task's own conversation, which a
//! later start resumes and follows by its name, only when the window for its first prompt has
//! closed or the session is over, and only if a fresh look then still finds it alone: resuming
//! somebody else's conversation would be worse than having shown its activity for a while.
use crate::agy::{self, Event, Seen};
use crate::board::{Board, Step};
use crate::hooks::{self, Told};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{mpsc::{self, Receiver, RecvTimeoutError, Sender}, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How often the record is read.
const EVERY: Duration = Duration::from_millis(500);
/// How long other conversations with the same first prompt are looked for once one is seen.
const SETTLE: Duration = Duration::from_secs(5);
/// How long after the start the first prompt may be recorded, in seconds, and how long before
/// it, for times kept in whole seconds.
const LATEST: i64 = 120;
const EARLIEST: i64 = 2;
/// The fact that keeps which conversation was read, and where the reading got to.
const READ: &str = "agy.read";
/// What the timeline says when the record is not found.
pub const MISSED: &str =
    "Antigravity's record of this session was not found, so the board cannot say what it is doing";
/// What the timeline says when another record began with the same prompt while the session's
/// own was followed.
pub const DOUBLED: &str =
    "Two Antigravity records began with this task's prompt, so the board cannot tell which is its own";

/// Live state reported by Antigravity's panel hub, shared with the transcript follower so
/// transcript-inferred turn stops and retryable errors do not move an active panel task to Review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubState {
    Unknown,
    Idle,
    Running,
    Waiting,
}

pub type Hub = Arc<Mutex<HubState>>;

/// How a session's record is to be followed, worked out before its program starts.
pub struct Plan {
    root: PathBuf,
    way: Way,
    began: i64,
    folder: String,
    /// The record may begin long after the start: a panel conversation the person has not
    /// written to yet. It is looked for until the end, and said missing only at the last read.
    patient: bool,
    /// Words the board put in front of the first prompt, left out of the prompt as it is shown.
    lead: Option<String>,
    /// Authoritative panel hub state when following a conversation owned by `panel ID`.
    hub: Option<Hub>,
}

enum Way {
    /// The conversation the program resumes, from where the reading of it got to.
    Resume { conversation: String, position: u64 },
    /// A new conversation, told by the prompt it was started with.
    Match { prompt: String },
    /// A new conversation with no prompt to tell it by.
    Blind,
}

impl Plan {
    /// For the session of an Antigravity task that is about to start with these arguments in this
    /// folder. None for any other provider's.
    pub fn new(db: &Board, id: u32, args: &[String], folder: &Path) -> Option<Plan> {
        if db.provider(id).ok()? != "antigravity" {
            return None;
        }
        let root = agy::store()?;
        let given = |flag: &str| args.iter().find_map(|a| a.strip_prefix(flag));
        let way = if let Some(conversation) = given("--conversation=") {
            // From where the reading of this conversation got to. A conversation nobody read is
            // taken from its end as it is now, so that nothing in it is told twice.
            let kept = db
                .fact(id, READ)
                .ok()
                .flatten()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .filter(|kept| kept["conversation"].as_str() == Some(conversation))
                .and_then(|kept| kept["position"].as_u64());
            let position = kept
                .or_else(|| Some(std::fs::metadata(agy::transcript(&root, conversation)?).ok()?.len()))
                .unwrap_or(0);
            Way::Resume {
                conversation: conversation.to_owned(),
                position,
            }
        } else if let Some(prompt) = given("--prompt-interactive=").filter(|p| !p.trim().is_empty()) {
            Way::Match {
                prompt: prompt.to_owned(),
            }
        } else {
            Way::Blind
        };
        Some(Plan {
            root,
            way,
            began: now(),
            folder: folder.to_string_lossy().into_owned(),
            patient: false,
            lead: None,
            hub: None,
        })
    }

    /// For a conversation that an editor window runs in Antigravity's panel, named by the window,
    /// so that nothing is matched. Its record is in the panel's store. A conversation the task
    /// carries on is read from where the last reading of it got to, or else from its end as it is
    /// now; a new one from its beginning. `lead` is what the board put in front of the prompt.
    pub fn panel(db: &Board, id: u32, conversation: &str, carried: bool, folder: &Path, lead: Option<String>, hub: Hub) -> Option<Plan> {
        let root = agy::panel_store()?;
        agy::transcript(&root, conversation)?;
        let position = if carried {
            db.fact(id, READ)
                .ok()
                .flatten()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .filter(|kept| kept["conversation"].as_str() == Some(conversation))
                .and_then(|kept| kept["position"].as_u64())
                .or_else(|| Some(std::fs::metadata(agy::transcript(&root, conversation)?).ok()?.len()))
                .unwrap_or(0)
        } else {
            0
        };
        Some(Plan {
            root,
            way: Way::Resume {
                conversation: conversation.to_owned(),
                position,
            },
            began: now(),
            folder: folder.to_string_lossy().into_owned(),
            patient: true,
            lead: lead.filter(|lead| !lead.trim().is_empty()),
            hub: Some(hub),
        })
    }

    /// Follow the record until the follower is dropped, which reads it a last time.
    pub fn follow(self, project: &Path, id: u32, attempt: u32) -> Follower {
        let (stop, stopped) = mpsc::channel();
        let project = project.to_path_buf();
        let thread = thread::spawn(move || {
            if let Ok(db) = Board::open(&project) {
                follow(db, &self, id, attempt, &stopped);
            }
        });
        Follower {
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

/// The reading of one session's record. Dropping it reads the record a last time and waits for
/// that to be recorded.
pub struct Follower {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Follower {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

enum State {
    Matching {
        prompt: String,
        first: Option<Instant>,
    },
    Following {
        conversation: String,
        position: u64,
        seen: Option<Seen>,
        /// It is to become the task's own with the next report.
        attach: bool,
        found: bool,
        /// The prompt it was found by, until it is known to be the task's own.
        unowned: Option<String>,
    },
    /// The record was not found, and the timeline is to say so.
    Missing,
    /// Another record began with the same prompt, and the timeline is to say so.
    Doubled,
    Done,
}

fn follow(mut db: Board, plan: &Plan, id: u32, attempt: u32, stopped: &Receiver<()>) {
    let mut state = match &plan.way {
        Way::Resume {
            conversation,
            position,
        } => State::Following {
            conversation: conversation.clone(),
            position: *position,
            seen: None,
            attach: false,
            found: false,
            unowned: None,
        },
        Way::Match { prompt } => State::Matching {
            prompt: prompt.clone(),
            first: None,
        },
        Way::Blind => State::Missing,
    };
    loop {
        let last = !matches!(stopped.recv_timeout(EVERY), Err(RecvTimeoutError::Timeout));
        look(&mut db, plan, id, attempt, &mut state, last);
        if last {
            // Once more, so that a reply the session ended on is read twice over a record that
            // did not change.
            look(&mut db, plan, id, attempt, &mut state, true);
            return;
        }
    }
}

fn look(db: &mut Board, plan: &Plan, id: u32, attempt: u32, state: &mut State, last: bool) {
    let late = last || now() > plan.began + LATEST;
    if let State::Matching { prompt, first } = state {
        let found = candidates(db, plan, prompt);
        if !found.is_empty() {
            first.get_or_insert_with(Instant::now);
        }
        if !late && !first.is_some_and(|at| at.elapsed() >= SETTLE) {
            return;
        }
        let twins = db.twins(id, prompt, plan.began - LATEST).unwrap_or(true);
        *state = match (found.as_slice(), twins) {
            // Followed from now on, and the task's own at once if the window has closed or the
            // session is over, for then this look is the last.
            ([only], false) => State::Following {
                conversation: only.clone(),
                position: 0,
                seen: None,
                attach: late,
                found: true,
                unowned: (!late).then(|| prompt.clone()),
            },
            _ => State::Missing,
        };
    }
    // A conversation followed by its first prompt becomes the task's own once the window has
    // closed or the session is over, if a fresh look then still finds it alone.
    if let State::Following {
        conversation,
        attach,
        unowned,
        ..
    } = state
    {
        if let Some(prompt) = unowned.take_if(|_| late) {
            let found = candidates(db, plan, &prompt);
            let twins = db.twins(id, &prompt, plan.began - LATEST).unwrap_or(true);
            if found.len() == 1 && found[0] == *conversation && !twins {
                *attach = true;
            } else {
                *state = State::Doubled;
            }
        }
    }
    if let State::Following {
        conversation,
        position,
        seen,
        attach,
        found,
        ..
    } = state
    {
        let Some(read) = agy::read(&plan.root, conversation, *position, *seen) else {
            if !*found && late && (!plan.patient || last) {
                *state = State::Missing;
                missing(db, id, attempt, state);
            }
            return;
        };
        *found = true;
        *seen = Some(read.seen);
        if read.events.is_empty() && read.position == *position && !*attach {
            return;
        }
        let mut told: Vec<Told> = read
            .events
            .iter()
            .map(|event| match (event, plan.lead.as_deref()) {
                (Event::Prompt(prompt), Some(lead)) => {
                    let (prompt, lead) = (prompt.replace("\r\n", "\n"), lead.replace("\r\n", "\n"));
                    match prompt.trim_start().strip_prefix(lead.trim()) {
                        Some(own) => report(&Event::Prompt(own.trim_start().to_owned()), &plan.folder),
                        None => report(event, &plan.folder),
                    }
                }
                _ => report(event, &plan.folder),
            })
            .collect();
        // Hold the hub lock across the state check and DB write so a concurrent PanelState update
        // cannot be overwritten by an older transcript-inferred Stop or StopFailure.
        let hub_guard = plan.hub.as_ref().map(|h| h.lock().unwrap_or_else(|e| e.into_inner()));
        if hub_guard.as_deref().is_some_and(|s| matches!(s, HubState::Running | HubState::Waiting)) {
            for item in &mut told {
                item.attention = None;
            }
        }
        let reports: Vec<_> = told.iter().map(Told::hooked).collect();
        let at = json!({ "conversation": conversation, "position": read.position }).to_string();
        let mine = attach.then_some(conversation.as_str());
        let polled = db.polled(id, attempt, &reports, (READ, &at), mine);
        drop(hub_guard);
        match polled {
            Ok(true) => {
                *position = read.position;
                *attach = false;
            }
            // Another task has the conversation, or this session is over.
            Ok(false) if *attach => *state = State::Missing,
            // A busy board: the same is read again next time.
            _ => {}
        }
    }
    missing(db, id, attempt, state);
}

// The conversations in the store that began with this prompt within the window, that no task
// has as its own.
fn candidates(db: &Board, plan: &Plan, prompt: &str) -> Vec<String> {
    let claimed = db.sessions().unwrap_or_default();
    agy::begun(&plan.root, prompt, plan.began - EARLIEST, plan.began + LATEST)
        .into_iter()
        .filter(|conversation| !claimed.contains(conversation))
        .collect()
}

// The timeline says once that the record was not found, or could not be told from another.
fn missing(db: &mut Board, id: u32, attempt: u32, state: &mut State) {
    let text = match state {
        State::Missing => MISSED,
        State::Doubled => DOUBLED,
        _ => return,
    };
    let step = Step {
        text: text.to_owned(),
        fold: None,
    };
    if db.stepped(id, attempt, &step).is_ok() {
        *state = State::Done;
    }
}

// What the record said, as a hook of another provider would have said it. It is marked as read
// from the record. It never says a turn is over, and delivery counts no turn by it.
fn report(event: &Event, folder: &str) -> Told {
    let said = match event {
        Event::Prompt(prompt) => json!({ "hook_event_name": "UserPromptSubmit", "prompt": prompt }),
        Event::Tool { name, input } => json!({
            "hook_event_name": "PostToolUse", "tool_name": name, "tool_input": input, "cwd": folder,
        }),
        Event::Waiting(tool) => json!({ "hook_event_name": "PermissionRequest", "tool_name": tool }),
        Event::Error(error) => json!({ "hook_event_name": "StopFailure", "error": error }),
        Event::Ended(reply) => json!({ "hook_event_name": "Stop", "last_assistant_message": reply }),
    };
    let mut told = hooks::told("antigravity", &said);
    told.turn = None;
    told.stop = false;
    told.session = None;
    let mut note: Value = serde_json::from_str(&told.note).unwrap_or_else(|_| json!({}));
    note["read"] = json!(true);
    told.note = note.to_string();
    told
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}
